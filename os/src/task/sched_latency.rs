//! Per-class scheduler run-queue latency histograms.
//!
//! A task records the raw tick at which it becomes ready; the dispatcher
//! converts the wait until it actually runs into nanoseconds and adds it to a
//! power-of-two bucket for its I/O/latency class (Background < Normal <
//! Critical). The histograms are lock-free (Relaxed atomics) so the hot path
//! never allocates or takes a lock. `/proc/sched_latency` renders counts,
//! max, p50/p90/p99 and the raw buckets.

use crate::fs::qos::IoClass;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use lazy_static::lazy_static;

const CLASSES: usize = 3;
const BUCKETS: usize = 64;

struct LatencyStats {
    counts: [AtomicU64; CLASSES],
    sums: [AtomicU64; CLASSES],
    maxs: [AtomicU64; CLASSES],
    hist: Vec<AtomicU64>,
}

impl LatencyStats {
    fn new() -> Self {
        let mut hist = Vec::with_capacity(CLASSES * BUCKETS);
        for _ in 0..CLASSES * BUCKETS {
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

/// Histogram collection switch (`/proc/sys/kernel/sched_latency_stats`).
static ENABLED: AtomicBool = AtomicBool::new(true);

pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub(crate) fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

fn class_index(class: IoClass) -> usize {
    match class {
        IoClass::Background => 0,
        IoClass::Normal => 1,
        IoClass::Critical => 2,
    }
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

/// Record that a task of `class` waited `wait_ticks` raw ticks in a run queue.
pub(crate) fn record_wait(wait_ticks: usize, class: IoClass) {
    if wait_ticks == 0 || !enabled() {
        return;
    }
    let ns = ticks_to_ns(wait_ticks as u64);
    let index = class_index(class);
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

pub(crate) fn snapshot() -> Vec<u8> {
    let stats = &*LATENCY;
    let names = ["background", "normal", "critical"];
    let mut out = alloc::string::String::new();
    for index in 0..CLASSES {
        let count = stats.counts[index].load(Ordering::Relaxed);
        let sum = stats.sums[index].load(Ordering::Relaxed);
        let max = stats.maxs[index].load(Ordering::Relaxed);
        let p50 = percentile(index, count, 50);
        let p90 = percentile(index, count, 90);
        let p99 = percentile(index, count, 99);
        out.push_str(&alloc::format!(
            "{} count={} sum_ns={} max_ns={} p50_ns={} p90_ns={} p99_ns={}\n",
            names[index], count, sum, max, p50, p90, p99
        ));
    }
    out.push_str(&alloc::format!("buckets={}\n", BUCKETS));
    for index in 0..CLASSES {
        out.push_str(names[index]);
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
