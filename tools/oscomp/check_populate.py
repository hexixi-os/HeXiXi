"""Validate one test_mem_bench.sh --populate cold boot."""
import re
import sys
from pathlib import Path


def validate(text, arch, cores, access, mode, phase):
    def require(ok, message):
        if not ok:
            raise ValueError(message)

    text = text.replace("\r", "")
    require(not re.search(r"panic|\[kfault\]|populate failed|terminating on signal|timed?\s*out", text, re.I),
            "guest or QEMU error")
    harts = re.findall(r"^\[smp\] hart (\d+) online\b", text, re.M)
    require(sorted(map(int, harts)) == (list(range(cores)) if cores > 1 else []), "wrong harts")
    require(re.findall(r"^mem_bench exit=(.*)$", text, re.M) == ["0"] and
            re.findall(r"Idle process exit with exit_code (\S+)", text) == ["0"], "abnormal exit")
    rows = [line for line in text.splitlines() if line.startswith("populate")]
    header = f"populate arch={arch} access={access} mode={mode} phase={phase} pages=128"
    require(rows and rows[0] == header, "wrong configuration")
    require(text.index(rows[-1]) < text.index("mem_bench exit=") < text.index("Idle process exit"),
            "invalid exit order")
    if len(rows) == 2 and phase == "check" and mode != "lazy":
        require(re.fullmatch(r"populate-skip errno=(0|22|38) resident=0", rows[1]), "invalid skip")
        return "SKIP " + rows[1]
    require(len(rows) == 3, "missing or duplicate record")

    def metrics(line, prefix, keys):
        require(line.startswith(prefix + " "), prefix)
        fields = {}
        for token in line[len(prefix):].split():
            key, _, value = token.partition("=")
            require(key not in fields and re.fullmatch(r"-?[0-9]+", value), token)
            fields[key] = int(value)
        require(set(fields) == set(keys.split()), "wrong metrics: " + line)
        return fields

    private = mode in ("map", "write")
    if phase == "check":
        c = metrics(rows[1], "populate-check", "rc initial prepared map_frames ready_frames ready_pins")
        require(c["rc"] == 0 and c["initial"] == (128 if mode == "map" else 0) and
                c["prepared"] == (0 if mode == "lazy" else 128), "prefault missing")
        require(c["ready_pins"] == (128 if mode == "read" else 0) and
                (not private or c["ready_frames"] >= 128), "wrong prefault type")
    else:
        t = metrics(rows[1], "populate-ns", "mmap advice first total")
        require(t["mmap"] > 0 and t["first"] > 0 and
                (t["advice"] > 0 if mode in ("read", "write") else t["advice"] == 0) and
                t["total"] == t["mmap"] + t["advice"] + t["first"], "invalid timings")

    s = metrics(rows[2], "populate-ok policy=lru capacity=256",
                "resident frames hits misses sectors evictions hot_hits hot_misses file_misses pins unpinned freed "
                "pressure_evictions reload_misses reload_sectors verified")
    require(s["resident"] == 128 and s["verified"] == 1, "verification failed")
    require(s["hits"] >= 0 and s["misses"] == 128 and s["sectors"] >= 1024, "cold reads")
    require(s["evictions"] > 0 and s["pressure_evictions"] > 0, "no evictions")
    pins = 0 if private or access == "write" else 128
    require(min(s["hot_hits"], s["hot_misses"]) >= 0 and s["hot_hits"] + s["hot_misses"] == 16,
            "wrong hot revisit count")
    # Private copies do not pin the original file frames during the scan.
    require(0 <= s["file_misses"] < 128 and (not pins or s["file_misses"] == 0) and
            s["reload_misses"] == 128 and s["reload_sectors"] >= 1024, "target pages not reclaimed")
    require(s["pins"] == s["unpinned"] == pins and s["frames"] >= 128 - pins and
            s["freed"] >= 128 - pins, "release failed")
    if phase == "check":
        peak = max(0, c["map_frames"], c["ready_frames"], s["frames"])
        return " ".join(rows[1:]) + f" sampled_peak={peak}"
    return " ".join(rows[1:])


if __name__ == "__main__":
    log, arch, cores, access, mode, phase = sys.argv[1:]
    try:
        print(validate(Path(log).read_text(errors="replace"), arch, int(cores), access, mode, phase))
    except ValueError as error:
        sys.exit(f"{log}: {error}")
