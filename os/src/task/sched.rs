//! CPU scheduling policy helpers.
//!
//! Fair policies (SCHED_NORMAL/BATCH/IDLE) run on an EEVDF-lite weighted fair
//! queue ordered by virtual runtime and virtual deadline. RT policies keep a
//! strict priority order and RR uses a fixed quantum; the deadline policy is
//! treated as the highest RT priority (parameterized CBS admission is not
//! implemented). Kernel-only workers use SCHED_BATCH so their block I/O is
//! Background class while remaining a normal fair task on the CPU.

use super::task::{SchedAttr, TaskControlBlockInner};
use hx_sched::VtimeKey;

pub(crate) const SCHED_NORMAL: u32 = 0;
pub(crate) const SCHED_FIFO: u32 = 1;
pub(crate) const SCHED_RR: u32 = 2;
pub(crate) const SCHED_BATCH: u32 = 3;
pub(crate) const SCHED_IDLE: u32 = 5;
pub(crate) const SCHED_DEADLINE: u32 = 6;

const IDLE_WEIGHT: u32 = 3;
const DEADLINE_PRIORITY: u32 = 100;
const MAX_RT_PRIORITY: u32 = 99;

/// Queue membership key for a ready task so detach can remove it in O(log n).
#[derive(Clone, Copy, Debug)]
pub(super) enum ReadyKey {
    Fair(VtimeKey),
    Rt { priority: u32, seq: u64 },
}

pub(crate) fn is_rt(policy: u32) -> bool {
    matches!(policy, SCHED_FIFO | SCHED_RR | SCHED_DEADLINE)
}

pub(crate) fn is_fair(policy: u32) -> bool {
    matches!(policy, SCHED_NORMAL | SCHED_BATCH | SCHED_IDLE)
}

/// Fair-class weight. SCHED_IDLE uses the Linux idle weight so it only runs
/// when no normally weighted fair task is runnable.
pub(crate) fn fair_weight(attr: &SchedAttr) -> u32 {
    if attr.policy == SCHED_IDLE {
        IDLE_WEIGHT
    } else {
        hx_sched::nice_to_weight(attr.nice)
    }
}

/// RT queue priority. Larger is higher priority; DEADLINE sits above RT.
pub(crate) fn rt_priority(attr: &SchedAttr) -> u32 {
    if attr.policy == SCHED_DEADLINE {
        DEADLINE_PRIORITY
    } else {
        attr.priority.clamp(1, MAX_RT_PRIORITY)
    }
}

fn timer_ticks_per_second() -> usize {
    crate::arch::timer_frequency().max(1)
}

/// Requested scheduling slice in raw timer ticks.
///
/// - Fair default: one 10 ms timer tick (BATCH requests two ticks). The timer
///   interrupt only fires every tick, so slices below one tick are not
///   expressible; a shorter requested slice still gets an earlier virtual
///   deadline through `sched_runtime`.
/// - A positive latency_nice stretches the request in 5-unit steps; a
///   negative value shortens it (down to one tick).
/// - `sched_runtime` (clamped by the syscall to 100 us..100 ms) overrides the
///   request and is converted to raw timer ticks (at most ten 10 ms ticks).
/// - FIFO/DEADLINE are non-preemptive by the tick; RR uses a 100 ms quantum.
pub(crate) fn slice_raw_ticks(attr: &SchedAttr) -> usize {
    let freq = timer_ticks_per_second();
    match attr.policy {
        SCHED_FIFO | SCHED_DEADLINE => usize::MAX,
        SCHED_RR => (freq / 10).max(1),
        _ => {
            let raw_per_tick = (freq / crate::timer::TICKS_PER_SEC).max(1);
            if attr.runtime != 0 {
                let raw = ((attr.runtime as u128 * freq as u128 + 999_999_999) / 1_000_000_000)
                    .max(1) as usize;
                return raw.clamp(1, 10 * raw_per_tick);
            }
            let base_ticks: usize = if attr.policy == SCHED_BATCH { 2 } else { 1 };
            let adjust = ((attr.latency_nice.clamp(-20, 19).abs() as usize) + 4) / 5;
            let ticks = if attr.latency_nice < 0 {
                base_ticks.saturating_sub(adjust).max(1)
            } else {
                base_ticks + adjust
            };
            (ticks * raw_per_tick).max(1)
        }
    }
}

pub(crate) fn is_rr(policy: u32) -> bool {
    policy == SCHED_RR
}


/// Snapshot the current task's scheduling state for the preemption check.
#[derive(Clone, Copy)]
pub(crate) struct YieldCheck {
    pub policy: u32,
    pub priority: u32,
    pub elapsed: u64,
    pub slice: usize,
    pub deadline: u64,
}

pub(crate) fn yield_check(inner: &TaskControlBlockInner, now: usize) -> YieldCheck {
    YieldCheck {
        policy: inner.sched.policy,
        priority: rt_priority(&inner.sched),
        elapsed: now.saturating_sub(inner.sched_dispatch_tick) as u64,
        slice: slice_raw_ticks(&inner.sched),
        deadline: inner.sched_deadline,
    }
}

/// Advance virtual runtime for the time the task actually ran and remember
/// the new dispatch timestamp. Only fair tasks charge virtual runtime; RT
/// tasks are ordered by priority and quantum.
pub(crate) fn charge_runtime(inner: &mut TaskControlBlockInner, now: u64) {
    let elapsed = now.saturating_sub(inner.sched_charge_tick as u64);
    if elapsed != 0 && is_fair(inner.sched.policy) {
        let weight = fair_weight(&inner.sched);
        inner.vruntime = hx_sched::charge_vruntime(inner.vruntime, elapsed, weight);
    }
    inner.sched_charge_tick = now as usize;
}

/// Per-task scheduling state exposed as `/proc/<pid>/sched`.
pub(crate) fn task_snapshot(task: &super::TaskControlBlock) -> alloc::string::String {
    let inner = task.inner_exclusive_access();
    let rt = is_rt(inner.sched.policy);
    alloc::format!(
        concat!(
            "policy={}\nnice={}\npriority={}\nlatency_nice={}\n",
            "is_rt={}\nweight={}\nslice_raw_ticks={}\n",
            "vruntime={}\ndeadline={}\ndispatch_tick={}\n",
        ),
        inner.sched.policy,
        inner.sched.nice,
        inner.sched.priority,
        inner.sched.latency_nice,
        usize::from(rt),
        if rt { 0 } else { fair_weight(&inner.sched) },
        slice_raw_ticks(&inner.sched),
        inner.vruntime,
        inner.sched_deadline,
        inner.sched_dispatch_tick,
    )
}

/// For an explicit yield, forfeit the remainder of the current request by
/// moving the task to its virtual deadline before charging the tiny elapsed
/// interval. Otherwise a task that still has the smallest vruntime would be
/// picked again immediately and never let a peer run.
pub(crate) fn forfeit_current_slice(inner: &mut TaskControlBlockInner) {
    if !is_fair(inner.sched.policy) {
        return;
    }
    let now = crate::arch::read_ticks();
    charge_runtime(inner, now as u64);
    inner.vruntime = inner.vruntime.max(inner.sched_deadline);
}
