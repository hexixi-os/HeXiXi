//! CPU scheduling policy helpers.
//!
//! Fair policies (SCHED_NORMAL/BATCH/IDLE) run on an EEVDF-lite weighted fair
//! queue ordered by virtual runtime and virtual deadline. RT policies keep a
//! strict priority order and RR uses a fixed quantum; the deadline policy is
//! scheduled by per-CPU CBS deadline queues with runtime/period admission
//! control and RT bandwidth throttling. Kernel-only workers use SCHED_BATCH so their block I/O is
//! Background class while remaining a normal fair task on the CPU.

use super::task::{SchedAttr, TaskControlBlockInner};
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use hx_abi::{Errno, SysResult};
use hx_sched::VtimeKey;
use lazy_static::lazy_static;

pub(crate) const SCHED_NORMAL: u32 = 0;
pub(crate) const SCHED_FIFO: u32 = 1;
pub(crate) const SCHED_RR: u32 = 2;
pub(crate) const SCHED_BATCH: u32 = 3;
pub(crate) const SCHED_IDLE: u32 = 5;
pub(crate) const SCHED_DEADLINE: u32 = 6;

const IDLE_WEIGHT: u32 = 3;
const MAX_RT_PRIORITY: u32 = 99;

/// Queue membership key for a ready task so detach can remove it in O(log n).
#[derive(Clone, Copy, Debug)]
pub(super) enum ReadyKey {
    Fair { group: u64, key: VtimeKey },
    Rt { priority: u32, seq: u64 },
    Deadline { deadline_tick: usize, seq: u64 },
}

pub(crate) fn is_rt(policy: u32) -> bool {
    matches!(policy, SCHED_FIFO | SCHED_RR)
}

pub(crate) fn is_deadline(policy: u32) -> bool {
    policy == SCHED_DEADLINE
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

/// RT queue priority. Larger is higher priority.
pub(crate) fn rt_priority(attr: &SchedAttr) -> u32 {
    attr.priority.clamp(1, MAX_RT_PRIORITY)
}

fn timer_ticks_per_second() -> usize {
    crate::arch::timer_frequency().max(1)
}

/// Requested scheduling slice in nanoseconds.
///
/// The slice is a scheduling request (virtual deadline), not a hard real-time
/// guarantee. `sched_runtime` overrides it for fair policies; otherwise a fair
/// task gets one 10 ms tick (BATCH: two ticks), stretched or shortened by
/// latency_nice in 5-unit steps, with a 1 ms floor. FIFO/DEADLINE have no
/// time slice; RR uses a 100 ms quantum.
pub(crate) fn slice_ns(attr: &SchedAttr) -> u64 {
    match attr.policy {
        SCHED_FIFO | SCHED_DEADLINE => u64::MAX,
        SCHED_RR => 100_000_000,
        _ => {
            // Experimental CPU-layer ablation: keep the policy semantics
            // (fair/RT/IDLE) but ignore latency_nice, sched_runtime and the
            // BATCH slice hint, giving every fair task the same 10 ms slice.
            // IoClass derivation is deliberately not changed by this switch.
            if !crate::fs::qos::cpu_class_enabled() {
                return 10_000_000;
            }
            if attr.runtime != 0 {
                return attr.runtime.clamp(100_000, 100_000_000);
            }
            let base_ns: u64 = if attr.policy == SCHED_BATCH { 20_000_000 } else { 10_000_000 };
            let step = ((attr.latency_nice.clamp(-20, 19).abs() as u64) + 4) / 5;
            if attr.latency_nice < 0 {
                base_ns.saturating_sub(step * 10_000_000).max(1_000_000)
            } else {
                (base_ns + step * 10_000_000).min(100_000_000)
            }
        }
    }
}

/// Group-entity slice: one regular timer tick (10 ms). Groups compete by
/// weight at this granularity; tasks inside a group keep their own slices.
pub(crate) fn group_slice_ticks() -> u64 {
    (timer_ticks_per_second() / crate::timer::TICKS_PER_SEC).max(1) as u64
}

/// Convert a duration in nanoseconds to raw timer ticks, rounding up so a
/// requested slice is never shortened below the request.
pub(crate) fn ns_to_ticks_ceil(ns: u64) -> usize {
    let freq = timer_ticks_per_second() as u128;
    let ticks = (u128::from(ns) * freq + 999_999_999) / 1_000_000_000;
    ticks.clamp(1, usize::MAX as u128) as usize
}

/// Convert an absolute raw tick to milliseconds, rounding up.
pub(crate) fn ticks_to_ms_ceil(ticks: usize) -> usize {
    let freq = timer_ticks_per_second() as u128;
    ((ticks as u128 * 1000 + freq - 1) / freq) as usize
}

/// Requested scheduling slice in raw timer ticks.
pub(crate) fn slice_raw_ticks(attr: &SchedAttr) -> usize {
    let ns = slice_ns(attr);
    if ns == u64::MAX {
        usize::MAX
    } else {
        ns_to_ticks_ceil(ns)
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
    pub now: usize,
    pub slice_end_tick: usize,
    pub deadline: u64,
    pub deadline_tick: usize,
    pub group: u64,
}

pub(crate) fn yield_check(inner: &TaskControlBlockInner, now: usize) -> YieldCheck {
    YieldCheck {
        policy: inner.sched.policy,
        priority: rt_priority(&inner.sched),
        now,
        slice_end_tick: inner.sched_slice_end_tick,
        deadline: inner.sched_deadline,
        deadline_tick: inner.dl_server_deadline_tick,
        group: inner.sched_group,
    }
}

/// Prepare the scheduling request for a task being dispatched. The slice end
/// is an absolute raw tick, so slices shorter than the 10 ms tick can still be
/// preempted by programming the timer at that tick.
pub(crate) fn setup_dispatch(inner: &mut TaskControlBlockInner, now: usize) {
    if inner.sched.policy == SCHED_DEADLINE && !inner.dl_initialized {
        inner.dl_server_deadline_tick = now.saturating_add(inner.dl_deadline_ticks);
        inner.dl_budget_ticks = inner.dl_runtime_ticks;
        inner.dl_initialized = true;
    }
    let slice = slice_raw_ticks(&inner.sched);
    inner.sched_slice_end_tick = if slice == usize::MAX {
        usize::MAX
    } else {
        now.saturating_add(slice)
    };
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
            "sched_group={}\ndl_budget_ticks={}\ndl_server_deadline_tick={}\n",
            "dl_throttled={}\n",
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
        inner.sched_group,
        inner.dl_budget_ticks,
        inner.dl_server_deadline_tick,
        usize::from(inner.dl_throttled),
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

/// Copy SCHED_DEADLINE CBS parameters from a scheduling attribute into the task.
pub(crate) fn apply_sched_change(inner: &mut TaskControlBlockInner, attr: &SchedAttr) {
    if attr.policy == SCHED_DEADLINE {
        inner.dl_runtime_ticks = ns_to_ticks_ceil(attr.runtime);
        inner.dl_deadline_ticks = ns_to_ticks_ceil(attr.deadline);
        inner.dl_period_ticks = ns_to_ticks_ceil(attr.period);
    } else {
        inner.dl_runtime_ticks = 0;
        inner.dl_deadline_ticks = 0;
        inner.dl_period_ticks = 0;
    }
    if attr.policy == SCHED_DEADLINE {
        let now = crate::arch::read_ticks();
        inner.dl_server_deadline_tick = now.saturating_add(inner.dl_deadline_ticks);
        inner.dl_budget_ticks = inner.dl_runtime_ticks;
        inner.dl_initialized = true;
        inner.dl_throttled = false;
    } else {
        inner.dl_budget_ticks = 0;
        inner.dl_server_deadline_tick = 0;
        inner.dl_initialized = false;
        inner.dl_throttled = false;
    }
}

// Admission control for SCHED_DEADLINE: the sum of runtime/period over all
// deadline tasks must not exceed the number of online CPUs. This is the
// classic root-domain utilisation test; it is global because tasks can
// migrate across CPUs.
lazy_static! {
    static ref DEADLINE_UTIL: crate::sync::IrqSpinLock<BTreeMap<usize, (u64, u64)>> =
        crate::sync::IrqSpinLock::new_leveled(BTreeMap::new(), 7, "Deadline admission");
}

fn util_ns_per_sec(runtime: u64, period: u64) -> u128 {
    u128::from(runtime) * 1_000_000_000u128 / u128::from(period.max(1))
}

/// Update the admission bookkeeping for `task` with its new scheduling
/// attributes. Returns EBUSY when a new deadline task would make the system
/// infeasible; a task leaving SCHED_DEADLINE is always removed.
pub(crate) fn update_deadline_admission(
    task: &Arc<super::TaskControlBlock>,
    attr: &SchedAttr,
) -> SysResult<()> {
    let ptr = Arc::as_ptr(task) as usize;
    let mut map = DEADLINE_UTIL.lock();
    if attr.policy != SCHED_DEADLINE {
        map.remove(&ptr);
        return Ok(());
    }
    let mut total = 0u128;
    for (&key, &(runtime, period)) in map.iter() {
        if key != ptr {
            total += util_ns_per_sec(runtime, period);
        }
    }
    total += util_ns_per_sec(attr.runtime, attr.period);
    let cpus = crate::arch::online_hart_mask().count_ones() as u128;
    if total > cpus * 1_000_000_000u128 {
        return Err(Errno::EBUSY);
    }
    map.insert(ptr, (attr.runtime, attr.period));
    Ok(())
}

pub(crate) fn deadline_release(task: &super::TaskControlBlock) {
    let ptr = task as *const _ as usize;
    DEADLINE_UTIL.lock().remove(&ptr);
}

/// Admit an inherited deadline policy at fork/clone. If the child would make
/// the deadline set infeasible it falls back to SCHED_NORMAL instead of
/// failing the fork; other inherited attributes are preserved.
pub(crate) fn admit_inherited_deadline(
    task: &Arc<super::TaskControlBlock>,
    attr: SchedAttr,
) -> SchedAttr {
    if attr.policy != SCHED_DEADLINE {
        return attr;
    }
    match update_deadline_admission(task, &attr) {
        Ok(()) => attr,
        Err(_) => SchedAttr {
            policy: SCHED_NORMAL,
            flags: attr.flags & 1,
            ..SchedAttr::default()
        },
    }
}
