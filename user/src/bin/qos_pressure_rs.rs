// LA64 (and generic user_lib) port of experiments/qos_pressure.c for the
// cross-architecture pressure matrix.  It intentionally uses only user_lib
// syscalls + Rust core atomics; no libc, no large heap.
#![no_std]
#![no_main]

#[macro_use]
extern crate user_lib;

use core::sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering};
use user_lib::{
    close, exit, open, read, sleep, syscall6, sys_unlinkat, thread_create, waittid, write,
    OpenFlags,
};

const SHARED_PATH: &str = "/qos_bg.dat\0";
const CRITICAL_PATH: &str = "/qos_crit.dat\0";
const NORMAL_PATH: &str = "/qos_norm.dat\0";
const CONFIG_PATH: &str = "/qos_config\0";
const MAX_SAMPLES: usize = 4096;
const MAX_BG: usize = 8;
const PAGE: usize = 4096;
const CHUNK: usize = 65536;

#[derive(Clone, Copy)]
struct Sample {
    write_ns: u64,
    fsync_ns: u64,
    total_ns: u64,
    rc: i32,
}
const ZERO_SAMPLE: Sample = Sample { write_ns: 0, fsync_ns: 0, total_ns: 0, rc: 0 };
static mut CRIT: [Sample; MAX_SAMPLES] = [ZERO_SAMPLE; MAX_SAMPLES];
static mut NORM: [Sample; MAX_SAMPLES] = [ZERO_SAMPLE; MAX_SAMPLES];
static mut PAGE_BUF: [u8; PAGE] = [0x41; PAGE];
static BG_BUF: [u8; CHUNK] = [0x5a; CHUNK];
static CRIT_REC: [u8; 256] = [0x43; 256];
static NORM_REC: [u8; 256] = [0x4e; 256];

static G_START: AtomicI32 = AtomicI32::new(0);
static G_MEASURE: AtomicI32 = AtomicI32::new(0);
static G_STOP: AtomicI32 = AtomicI32::new(0);
static G_READY: AtomicI32 = AtomicI32::new(0);
static G_SETUP_ERR: AtomicI32 = AtomicI32::new(0);
static G_CRIT_N: AtomicUsize = AtomicUsize::new(0);
static G_NORM_N: AtomicUsize = AtomicUsize::new(0);
static G_CRIT_ERR: AtomicUsize = AtomicUsize::new(0);
static G_NORM_ERR: AtomicUsize = AtomicUsize::new(0);
static G_BG_BYTES: AtomicU64 = AtomicU64::new(0);
static G_BG_ERR: AtomicU64 = AtomicU64::new(0);
static G_BG_GAP: AtomicU64 = AtomicU64::new(0);

static G_MASK: AtomicI32 = AtomicI32::new(0);
static G_WARMUP_MS: AtomicI32 = AtomicI32::new(0);
static G_DURATION_MS: AtomicI32 = AtomicI32::new(0);
static G_BG_THREADS: AtomicI32 = AtomicI32::new(1);
static G_REGION_MB: AtomicI32 = AtomicI32::new(0);
static G_PERIOD_US: AtomicI32 = AtomicI32::new(20000);
static G_STATS: AtomicI32 = AtomicI32::new(1);
static G_BG_FD: AtomicI32 = AtomicI32::new(-1);
static G_CRIT_FD: AtomicI32 = AtomicI32::new(-1);
static G_NORM_FD: AtomicI32 = AtomicI32::new(-1);

#[repr(C)]
#[derive(Clone, Copy)]
struct SchedAttr {
    size: u32,
    policy: u32,
    flags: u64,
    nice: i32,
    priority: u32,
    runtime: u64,
    deadline: u64,
    period: u64,
    util_min: u32,
    util_max: u32,
    latency_nice: i32,
}
impl SchedAttr {
    const fn zero(size: u32) -> Self {
        Self {
            size,
            policy: 0,
            flags: 0,
            nice: 0,
            priority: 0,
            runtime: 0,
            deadline: 0,
            period: 0,
            util_min: 0,
            util_max: 0,
            latency_nice: 0,
        }
    }
}

const SYS_PWRITE64: usize = 68;
const SYS_FSYNC: usize = 82;
const SYS_CLOCK_GETTIME: usize = 113;
const SYS_SCHED_SETSCHEDULER: usize = 119;
const SYS_FTRUNCATE: usize = 46;
const SYS_SCHED_SETATTR: usize = 274;
const SCHED_BATCH: usize = 3;
const SCHED_FLAG_LATENCY_NICE: u64 = 0x80;

fn now_ns() -> u64 {
    let mut ts = [0usize; 2];
    let r = unsafe { syscall6(SYS_CLOCK_GETTIME, [1, ts.as_mut_ptr() as usize, 0, 0, 0, 0]) };
    if r == 0 {
        (ts[0] as u64) * 1_000_000_000u64 + ts[1] as u64
    } else {
        0
    }
}

fn sleep_ms(ms: i32) {
    if ms > 0 {
        sleep(ms as usize);
    }
}

fn pwrite_bytes(fd: i32, ptr: *const u8, len: usize, off: u64) -> isize {
    unsafe { syscall6(SYS_PWRITE64, [fd as usize, ptr as usize, len, off as usize, 0, 0]) }
}

fn fsync_fd(fd: i32) -> isize {
    unsafe { syscall6(SYS_FSYNC, [fd as usize, 0, 0, 0, 0, 0]) }
}

fn ftruncate_fd(fd: i32, size: u64) -> isize {
    unsafe { syscall6(SYS_FTRUNCATE, [fd as usize, size as usize, 0, 0, 0, 0]) }
}

fn set_attr(policy: u32, latency_nice: i32, flags: u64) -> isize {
    let attr = SchedAttr {
        policy,
        flags,
        latency_nice,
        ..SchedAttr::zero(60)
    };
    unsafe { syscall6(SYS_SCHED_SETATTR, [0, &attr as *const SchedAttr as usize, 0, 0, 0, 0]) }
}

fn set_batch() -> isize {
    let sp: i32 = 0;
    unsafe {
        syscall6(
            SYS_SCHED_SETSCHEDULER,
            [0, SCHED_BATCH, &sp as *const i32 as usize, 0, 0, 0],
        )
    }
}

fn atoi_slice(s: &[u8]) -> Option<i32> {
    let mut i = 0;
    while i < s.len() && (s[i] == b' ' || s[i] == b'\t' || s[i] == b'\n' || s[i] == b'\r') {
        i += 1;
    }
    let mut v: i32 = 0;
    let mut any = false;
    while i < s.len() && s[i] >= b'0' && s[i] <= b'9' {
        v = v * 10 + (s[i] - b'0') as i32;
        any = true;
        i += 1;
    }
    if any { Some(v) } else { None }
}

fn parse_config() -> bool {
    let fd = open(CONFIG_PATH, OpenFlags::RDONLY);
    if fd < 0 {
        return false;
    }
    let mut buf = [0u8; 128];
    let n = read(fd as usize, &mut buf);
    close(fd as usize);
    if n <= 0 {
        return false;
    }
    let s = &buf[..n as usize];
    let mut vals = [0i32; 7];
    vals[6] = 1;
    let mut count = 0;
    let mut start = 0;
    let mut i = 0;
    while i <= s.len() && count < 7 {
        if i == s.len() || s[i] == b' ' || s[i] == b'\n' || s[i] == b'\r' || s[i] == b'\t' {
            if i > start {
                if let Some(v) = atoi_slice(&s[start..i]) {
                    vals[count] = v;
                    count += 1;
                }
            }
            start = i + 1;
        }
        i += 1;
    }
    if count < 6 {
        return false;
    }
    G_MASK.store(vals[0], Ordering::Relaxed);
    G_WARMUP_MS.store(vals[1], Ordering::Relaxed);
    G_DURATION_MS.store(vals[2], Ordering::Relaxed);
    G_BG_THREADS.store(vals[3], Ordering::Relaxed);
    G_REGION_MB.store(vals[4], Ordering::Relaxed);
    G_PERIOD_US.store(vals[5], Ordering::Relaxed);
    G_STATS.store(vals[6], Ordering::Relaxed);
    true
}

fn write_plain(fd: i32, b: &[u8]) {
    let mut off = 0usize;
    while off < b.len() {
        let r = write(fd as usize, &b[off..]);
        if r <= 0 {
            break;
        }
        off += r as usize;
    }
}

fn write_proc(path: &str, value: i32) -> bool {
    let fd = open(path, OpenFlags::WRONLY);
    if fd < 0 {
        return false;
    }
    let mut buf = [0u8; 16];
    let mut n = 0usize;
    let v = if value < 0 { 0 } else { value as u32 };
    let mut digits = [0u8; 10];
    let mut dn = 0usize;
    let mut x = v;
    if x == 0 {
        digits[0] = b'0';
        dn = 1;
    } else {
        while x > 0 && dn < 10 {
            digits[dn] = b'0' + (x % 10) as u8;
            x /= 10;
            dn += 1;
        }
    }
    while dn > 0 {
        dn -= 1;
        buf[n] = digits[dn];
        n += 1;
    }
    buf[n] = b'\n';
    n += 1;
    let r = write(fd as usize, &buf[..n]);
    close(fd as usize);
    r == n as isize
}

// Small static output buffer: avoids thousands of UART writes for raw samples.
static mut OUT: [u8; 8192] = [0u8; 8192];
static mut OUT_N: usize = 0;

fn flush_out() {
    unsafe {
        if OUT_N > 0 {
            write_plain(1, core::slice::from_raw_parts(OUT.as_ptr(), OUT_N));
            OUT_N = 0;
        }
    }
}

fn out_bytes(s: &[u8]) {
    unsafe {
        let mut i = 0;
        while i < s.len() {
            if OUT_N == OUT.len() {
                flush_out();
            }
            OUT[OUT_N] = s[i];
            OUT_N += 1;
            i += 1;
        }
    }
}

fn out_str(s: &str) {
    out_bytes(s.as_bytes());
}

fn out_u64(mut v: u64) {
    let mut digits = [0u8; 20];
    let mut n = 0usize;
    if v == 0 {
        out_bytes(b"0");
        return;
    }
    while v > 0 && n < 20 {
        digits[n] = b'0' + (v % 10) as u8;
        v /= 10;
        n += 1;
    }
    let mut rev = [0u8; 20];
    let mut j = 0;
    while n > 0 {
        n -= 1;
        rev[j] = digits[n];
        j += 1;
    }
    out_bytes(&rev[..j]);
}

fn out_i64(v: i64) {
    if v < 0 {
        out_bytes(b"-");
        out_u64((-v) as u64);
    } else {
        out_u64(v as u64);
    }
}

fn prepare_file(path: &str, size: u64) -> i32 {
    let fd = open(
        path,
        OpenFlags::RDWR | OpenFlags::CREATE | OpenFlags::TRUNC,
    );
    if fd < 0 {
        return -1;
    }
    if ftruncate_fd(fd as i32, size) != 0 {
        return -1;
    }
    let n = unsafe {
        syscall6(
            SYS_PWRITE64,
            [fd as i32 as usize, PAGE_BUF.as_ptr() as usize, PAGE, 0, 0, 0],
        )
    };
    if n != PAGE as isize || fsync_fd(fd as i32) != 0 {
        return -1;
    }
    fd as i32
}

fn write_loop(fd: i32, period_us: i32, is_critical: bool) -> ! {
    G_READY.fetch_add(1, Ordering::AcqRel);
    while G_START.load(Ordering::Acquire) == 0 {
        sleep(1);
    }
    let period_ns = (period_us as u64) * 1000u64;
    let mut seq: u64 = 0;
    while G_STOP.load(Ordering::Acquire) == 0 {
        let cycle = now_ns();
        let rec = if is_critical { &CRIT_REC } else { &NORM_REC };
        let w0 = now_ns();
        let n = pwrite_bytes(fd, rec.as_ptr(), rec.len(), 0);
        let w1 = now_ns();
        let frc = fsync_fd(fd);
        let w2 = now_ns();
        let err = if frc == 0 && n == rec.len() as isize {
            0i32
        } else if frc != 0 {
            -1
        } else {
            -100
        };
        if G_MEASURE.load(Ordering::Acquire) != 0 {
            if is_critical {
                let idx = G_CRIT_N.fetch_add(1, Ordering::AcqRel);
                if idx < MAX_SAMPLES {
                    unsafe {
                        let p = core::ptr::addr_of_mut!(CRIT) as *mut Sample;
                        p.add(idx).write(Sample {
                            write_ns: w1 - w0,
                            fsync_ns: w2 - w1,
                            total_ns: w2 - w0,
                            rc: err,
                        });
                    }
                }
                if err != 0 {
                    G_CRIT_ERR.fetch_add(1, Ordering::Relaxed);
                }
            } else {
                let idx = G_NORM_N.fetch_add(1, Ordering::AcqRel);
                if idx < MAX_SAMPLES {
                    unsafe {
                        let p = core::ptr::addr_of_mut!(NORM) as *mut Sample;
                        p.add(idx).write(Sample {
                            write_ns: w1 - w0,
                            fsync_ns: w2 - w1,
                            total_ns: w2 - w0,
                            rc: err,
                        });
                    }
                }
                if err != 0 {
                    G_NORM_ERR.fetch_add(1, Ordering::Relaxed);
                }
            }
        } else if err != 0 {
            if is_critical {
                G_CRIT_ERR.fetch_add(1, Ordering::Relaxed);
            } else {
                G_NORM_ERR.fetch_add(1, Ordering::Relaxed);
            }
        }
        seq = seq.wrapping_add(1);
        let elapsed = w2.saturating_sub(cycle);
        if elapsed < period_ns {
            let rem = period_ns - elapsed;
            let ms = ((rem + 999_999u64) / 1_000_000u64) as i32;
            sleep_ms(ms);
        }
    }
    exit(0)
}

fn critical_entry() -> ! {
    if set_attr(0, -20, SCHED_FLAG_LATENCY_NICE) != 0 {
        G_SETUP_ERR.fetch_add(1, Ordering::Relaxed);
    }
    write_loop(G_CRIT_FD.load(Ordering::Acquire), G_PERIOD_US.load(Ordering::Acquire), true)
}

fn normal_entry() -> ! {
    if set_attr(0, 0, 0) != 0 {
        G_SETUP_ERR.fetch_add(1, Ordering::Relaxed);
    }
    write_loop(G_NORM_FD.load(Ordering::Acquire), 50000, false)
}

fn background_entry(tid: usize) -> ! {
    if set_batch() != 0 {
        G_SETUP_ERR.fetch_add(1, Ordering::Relaxed);
    }
    G_READY.fetch_add(1, Ordering::AcqRel);
    while G_START.load(Ordering::Acquire) == 0 {
        sleep(1);
    }
    let fd = open(SHARED_PATH, OpenFlags::RDWR);
    if fd < 0 {
        G_BG_ERR.fetch_add(1, Ordering::Relaxed);
        exit(0)
    }
    let region = (G_REGION_MB.load(Ordering::Acquire) as u64) * 1024 * 1024;
    let nbg = G_BG_THREADS.load(Ordering::Acquire) as u64;
    let mut per = (region / nbg) & !(CHUNK as u64 - 1);
    if per < CHUNK as u64 {
        per = CHUNK as u64;
    }
    let start = per * (tid as u64);
    let mut end = start + per;
    if end > region || tid as u64 == nbg - 1 {
        end = region;
    }
    let mut off = start;
    let mut last = now_ns();
    let mut max_gap: u64 = 0;
    while G_STOP.load(Ordering::Acquire) == 0 {
        let mut want = CHUNK as u64;
        if off + want > end {
            want = end.saturating_sub(off);
        }
        if want == 0 {
            off = start;
            continue;
        }
        let n = pwrite_bytes(fd as i32, BG_BUF.as_ptr(), want as usize, off);
        let done_at = now_ns();
        if n != want as isize {
            G_BG_ERR.fetch_add(1, Ordering::Relaxed);
            sleep(1);
            continue;
        }
        let gap = done_at.saturating_sub(last);
        if gap > max_gap {
            max_gap = gap;
        }
        last = done_at;
        G_BG_BYTES.fetch_add(n as u64, Ordering::Relaxed);
        off += want;
        if off >= end {
            off = start;
        }
    }
    G_BG_GAP.store(max_gap, Ordering::Relaxed);
    close(fd as usize);
    exit(0)
}

fn emit_sample(kind: &str, idx: usize, s: Sample) {
    out_str("QOS_RAW,");
    out_str(kind);
    out_bytes(b",");
    out_u64(idx as u64);
    out_bytes(b",");
    out_u64(s.write_ns);
    out_bytes(b",");
    out_u64(s.fsync_ns);
    out_bytes(b",");
    out_u64(s.total_ns);
    out_bytes(b",");
    out_i64(s.rc as i64);
    out_bytes(b"\n");
}

#[no_mangle]
pub fn main() -> i32 {
    if !parse_config() {
        out_str("QOS_ERROR,config\n");
        flush_out();
        return 2;
    }
    let nbg = G_BG_THREADS.load(Ordering::Acquire) as usize;
    if nbg == 0 || nbg > MAX_BG {
        out_str("QOS_ERROR,bg_threads\n");
        flush_out();
        return 2;
    }
    if !write_proc("/proc/sys/kernel/qos_ablation\0", G_MASK.load(Ordering::Acquire)) {
        out_str("QOS_ERROR,ablation\n");
        flush_out();
        return 2;
    }
    let _ = write_proc(
        "/proc/sys/kernel/sched_latency_stats\0",
        G_STATS.load(Ordering::Acquire),
    );
    out_str("QOS_CONFIG,mask=");
    out_i64(G_MASK.load(Ordering::Acquire) as i64);
    out_str(",warmup_ms=");
    out_i64(G_WARMUP_MS.load(Ordering::Acquire) as i64);
    out_str(",duration_ms=");
    out_i64(G_DURATION_MS.load(Ordering::Acquire) as i64);
    out_str(",bg_threads=");
    out_i64(nbg as i64);
    out_str(",region_mb=");
    out_i64(G_REGION_MB.load(Ordering::Acquire) as i64);
    out_str(",period_us=");
    out_i64(G_PERIOD_US.load(Ordering::Acquire) as i64);
    out_str("\n");
    let region = (G_REGION_MB.load(Ordering::Acquire) as u64) * 1024 * 1024;
    let bgfd = prepare_file(SHARED_PATH, region);
    let cfd = prepare_file(CRITICAL_PATH, 4096);
    let nfd = prepare_file(NORMAL_PATH, 4096);
    if bgfd < 0 || cfd < 0 || nfd < 0 {
        out_str("QOS_ERROR,prepare_file\n");
        flush_out();
        return 3;
    }
    G_BG_FD.store(bgfd, Ordering::Release);
    G_CRIT_FD.store(cfd, Ordering::Release);
    G_NORM_FD.store(nfd, Ordering::Release);
    let mut bg_tids = [0isize; MAX_BG];
    for i in 0..nbg {
        let f: fn(usize) -> ! = background_entry;
        bg_tids[i] = thread_create(f as usize, i);
    }
    let crit_tid = thread_create(critical_entry as usize, 0);
    let norm_tid = thread_create(normal_entry as usize, 0);
    let total = (nbg + 2) as i32;
    while G_READY.load(Ordering::Acquire) < total {
        sleep(1);
    }
    sleep_ms(50);
    let start_at = now_ns();
    G_START.store(1, Ordering::Release);
    sleep_ms(G_WARMUP_MS.load(Ordering::Acquire));
    G_MEASURE.store(1, Ordering::Release);
    let measure_at = now_ns();
    sleep_ms(G_DURATION_MS.load(Ordering::Acquire));
    let measure_end = now_ns();
    G_STOP.store(1, Ordering::Release);
    for i in 0..nbg {
        waittid(bg_tids[i] as usize);
    }
    waittid(crit_tid as usize);
    waittid(norm_tid as usize);
    let cn = G_CRIT_N.load(Ordering::Acquire).min(MAX_SAMPLES);
    let nn = G_NORM_N.load(Ordering::Acquire).min(MAX_SAMPLES);
    unsafe {
        let pc = core::ptr::addr_of!(CRIT) as *const Sample;
        for i in 0..cn {
            emit_sample("critical", i, core::ptr::read(pc.add(i)));
        }
        let pn = core::ptr::addr_of!(NORM) as *const Sample;
        for i in 0..nn {
            emit_sample("normal", i, core::ptr::read(pn.add(i)));
        }
    }
    out_str("QOS_SUMMARY,critical,samples=");
    out_u64(cn as u64);
    out_str(",errors=");
    out_u64(G_CRIT_ERR.load(Ordering::Acquire) as u64);
    out_str("\nQOS_SUMMARY,normal,samples=");
    out_u64(nn as u64);
    out_str(",errors=");
    out_u64(G_NORM_ERR.load(Ordering::Acquire) as u64);
    out_str("\nQOS_SUMMARY,background,bytes=");
    out_u64(G_BG_BYTES.load(Ordering::Acquire));
    out_str(",errors=");
    out_u64(G_BG_ERR.load(Ordering::Acquire));
    out_str(",max_gap_ns=");
    out_u64(G_BG_GAP.load(Ordering::Acquire));
    out_str("\nQOS_SUMMARY,setup_errors=");
    out_i64(G_SETUP_ERR.load(Ordering::Acquire) as i64);
    out_str(",actual_ms=");
    out_u64((measure_end.saturating_sub(start_at)) / 1_000_000u64);
    out_str(",measure_start_offset_ms=");
    out_u64((measure_at.saturating_sub(start_at)) / 1_000_000u64);
    out_str("\nQOS_DONE\n");
    flush_out();
    unsafe {
        let p = SHARED_PATH.as_ptr();
        let _ = sys_unlinkat(-100, p, 0);
    }
    close(bgfd as usize);
    close(cfd as usize);
    close(nfd as usize);
    0
}
