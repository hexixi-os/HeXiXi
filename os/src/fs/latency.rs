//! Filesystem wait-latency histograms.
//!
//! Block-queue waits, page-cache loads, fsync and dirty throttling record the
//! raw ticks spent waiting; `record` converts them into nanoseconds and adds
//! them to a per-wait-kind power-of-two bucket. The histograms are lock-free
//! (Relaxed atomics) so the hot path never allocates or takes a lock.
//! `/proc/fs_latency` renders counts, max, p50/p90/p99, the raw buckets and
//! the shared collection switch.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use lazy_static::lazy_static;

const KINDS: usize = 14;
const BUCKETS: usize = 64;

/// Filesystem wait categories, rendered in index order by `/proc/fs_latency`.
/// The first four are the original aggregate waits; the remaining entries
/// decompose them: software queue vs. device service, and fsync's wait for an
/// in-progress background writeback vs. its own writeback vs. the final flush.
/// Buckets are lower-bound power-of-two estimates; exact samples live in the
/// evaluation harness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaitKind {
    BlockQueue,
    PageLoad,
    Fsync,
    DirtyThrottle,
    BlockSoftwareQueue,
    BlockDeviceService,
    FsyncWaitWriteback,
    FsyncOwnWriteback,
    FsyncDeviceFlush,
    Ext4WriteLockBackground,
    Ext4WriteLockNormal,
    Ext4WriteLockCritical,
    Ext4SyncDeviceWorker,
    Ext4FlushJobWait,
}

impl WaitKind {
    const fn index(self) -> usize {
        match self {
            Self::BlockQueue => 0,
            Self::PageLoad => 1,
            Self::Fsync => 2,
            Self::DirtyThrottle => 3,
            Self::BlockSoftwareQueue => 4,
            Self::BlockDeviceService => 5,
            Self::FsyncWaitWriteback => 6,
            Self::FsyncOwnWriteback => 7,
            Self::FsyncDeviceFlush => 8,
            Self::Ext4WriteLockBackground => 9,
            Self::Ext4WriteLockNormal => 10,
            Self::Ext4WriteLockCritical => 11,
            Self::Ext4SyncDeviceWorker => 12,
            Self::Ext4FlushJobWait => 13,
        }
    }
}

const NAMES: [&str; KINDS] = [
    "block_queue",
    "page_load",
    "fsync",
    "dirty_throttle",
    "block_software_queue",
    "block_device_service",
    "fsync_wait_writeback",
    "fsync_own_writeback",
    "fsync_device_flush",
    "ext4_write_lock_background",
    "ext4_write_lock_normal",
    "ext4_write_lock_critical",
    "ext4_sync_device_worker",
    "ext4_flush_job_wait",
];

struct LatencyStats {
    counts: [AtomicU64; KINDS],
    sums: [AtomicU64; KINDS],
    maxs: [AtomicU64; KINDS],
    hist: Vec<AtomicU64>,
}

impl LatencyStats {
    fn new() -> Self {
        let mut hist = Vec::with_capacity(KINDS * BUCKETS);
        for _ in 0..KINDS * BUCKETS {
            hist.push(AtomicU64::new(0));
        }
        Self {
            counts: core::array::from_fn(|_| AtomicU64::new(0)),
            sums: core::array::from_fn(|_| AtomicU64::new(0)),
            maxs: core::array::from_fn(|_| AtomicU64::new(0)),
            hist,
        }
    }
}

lazy_static! {
    static ref LATENCY: LatencyStats = LatencyStats::new();
}

fn bucket(ns: u64) -> usize {
    if ns == 0 {
        0
    } else {
        (64 - ns.leading_zeros() as usize).min(BUCKETS - 1)
    }
}

fn ticks_to_ns(ticks: u64) -> u64 {
    let freq = crate::arch::timer_frequency().max(1) as u128;
    ((u128::from(ticks) * 1_000_000_000) / freq).min(u128::from(u64::MAX)) as u64
}

/// Record that a filesystem operation of `kind` waited `ticks` raw ticks.
/// Zero-length waits (e.g. an uncontended fast path) and disabled collection
/// (`/proc/sys/kernel/sched_latency_stats` == 0) are skipped.
pub(crate) fn record(kind: WaitKind, ticks: usize) {
    if ticks == 0 || !crate::task::sched_latency_enabled() {
        return;
    }
    let ns = ticks_to_ns(ticks as u64);
    let index = kind.index();
    let stats = &*LATENCY;
    stats.counts[index].fetch_add(1, Ordering::Relaxed);
    stats.sums[index].fetch_add(ns, Ordering::Relaxed);
    let mut current = stats.maxs[index].load(Ordering::Relaxed);
    while ns > current {
        match stats.maxs[index].compare_exchange_weak(
            current,
            ns,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => break,
            Err(next) => current = next,
        }
    }
    stats.hist[index * BUCKETS + bucket(ns)].fetch_add(1, Ordering::Relaxed);
}

fn percentile(index: usize, count: u64, percent: u64) -> u64 {
    if count == 0 {
        return 0;
    }
    let target = ((count * percent + 99) / 100).max(1);
    let mut seen = 0u64;
    let stats = &*LATENCY;
    for b in 0..BUCKETS {
        seen += stats.hist[index * BUCKETS + b].load(Ordering::Relaxed);
        if seen >= target {
            return if b == 0 { 0 } else { 1u64 << (b - 1) };
        }
    }
    1u64 << (BUCKETS - 1)
}

fn push_kind_line(out: &mut alloc::string::String, stats: &LatencyStats, index: usize) {
    let count = stats.counts[index].load(Ordering::Relaxed);
    let sum = stats.sums[index].load(Ordering::Relaxed);
    let max = stats.maxs[index].load(Ordering::Relaxed);
    let p50 = percentile(index, count, 50);
    let p90 = percentile(index, count, 90);
    let p99 = percentile(index, count, 99);
    out.push_str(&alloc::format!(
        "{} count={} sum_ns={} max_ns={} p50_ns={} p90_ns={} p99_ns={}\n",
        NAMES[index], count, sum, max, p50, p90, p99
    ));
}

pub(crate) fn snapshot() -> Vec<u8> {
    let stats = &*LATENCY;
    let mut out = alloc::string::String::new();
    // Keep the original four summary lines and `enabled=`/`buckets=` within
    // the first 512 bytes: vfs_abi_test reads `/proc/fs_latency` with a fixed
    // 512-byte buffer. Decomposition kinds follow the legacy header.
    for index in 0..4 {
        push_kind_line(&mut out, stats, index);
    }
    out.push_str(&alloc::format!(
        "enabled={}\n",
        usize::from(crate::task::sched_latency_enabled())
    ));
    out.push_str(&alloc::format!("buckets={}\n", BUCKETS));
    for index in 4..KINDS {
        push_kind_line(&mut out, stats, index);
    }
    for index in 0..KINDS {
        out.push_str(NAMES[index]);
        out.push_str("_buckets=");
        for b in 0..BUCKETS {
            if b != 0 {
                out.push(',');
            }
            out.push_str(&alloc::format!(
                "{}",
                stats.hist[index * BUCKETS + b].load(Ordering::Relaxed)
            ));
        }
        out.push('\n');
    }
    out.into_bytes()
}
