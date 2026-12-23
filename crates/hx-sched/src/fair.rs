//! EEVDF-lite weighted fair scheduling primitives.
//!
//! Virtual time (`vruntime`) is measured in `ticks * NICE_0_WEIGHT` units: a
//! nice-0 task accrues [`NICE_0_WEIGHT`] (1024) vruntime units per hardware
//! tick. Both the charge for running `delta_ticks` and the deadline delta for
//! a `slice_ticks` slice scale as `ticks * 1024 * 1024 / weight`, so a task
//! with twice the weight accrues half the virtual time per tick.

use alloc::collections::BTreeMap;

use crate::QueueEntry;

/// Weight of a nice-0 task, and the vruntime units accrued per tick at nice 0.
pub const NICE_0_WEIGHT: u32 = 1024;
/// Lowest (highest-priority) nice value supported by [`nice_to_weight`].
pub const MIN_NICE: i32 = -20;
/// Highest (lowest-priority) nice value supported by [`nice_to_weight`].
pub const MAX_NICE: i32 = 19;

/// Standard Linux `sched_prio_to_weight` table, indexed by `nice - MIN_NICE`.
const SCHED_PRIO_TO_WEIGHT: [u32; 40] = [
    88761, 71755, 56483, 46273, 36291, 29154, 23254, 18705, 14949, 11916, 9548, 7620, 6100, 4904,
    3906, 3121, 2501, 1991, 1586, 1277, 1024, 820, 655, 526, 423, 335, 272, 215, 172, 137, 110, 87,
    70, 56, 45, 36, 29, 23, 18, 15,
];

/// Maps a nice value to its scheduling weight using the Linux
/// `sched_prio_to_weight` table. Inputs outside `MIN_NICE..=MAX_NICE` are
/// clamped to that range. Nice 0 maps to [`NICE_0_WEIGHT`] (1024); a larger
/// weight means more CPU time per unit of virtual time.
pub fn nice_to_weight(nice: i32) -> u32 {
    let nice = nice.clamp(MIN_NICE, MAX_NICE);
    SCHED_PRIO_TO_WEIGHT[(nice - MIN_NICE) as usize]
}

/// Converts a tick delta into vruntime units for `weight`:
/// `ticks * 1024 * 1024 / weight`, rounded down and saturating at `u64::MAX`.
///
/// The intermediate arithmetic runs in `u128`, so the quotient is exact
/// whenever it fits in `u64`. `weight == 0` is outside the scheduling contract
/// and is treated as `1` so the result saturates instead of trapping on
/// division by zero.
fn vruntime_delta(ticks: u64, weight: u32) -> u64 {
    let weight = u128::from(weight.max(1));
    let scaled = u128::from(ticks) * u128::from(NICE_0_WEIGHT) * u128::from(NICE_0_WEIGHT) / weight;
    scaled.min(u128::from(u64::MAX)) as u64
}

/// Charges `delta_ticks` of CPU time at `weight` to `vruntime`.
///
/// vruntime is in `ticks * NICE_0_WEIGHT` units: a nice-0 task adds exactly
/// 1024 per tick, and in general the charge is
/// `delta_ticks * 1024 * 1024 / weight` (rounded down, saturated). The result
/// is `vruntime + charge`, saturating at `u64::MAX`.
pub fn charge_vruntime(vruntime: u64, delta_ticks: u64, weight: u32) -> u64 {
    vruntime.saturating_add(vruntime_delta(delta_ticks, weight))
}

/// Returns the virtual deadline `vruntime + slice_ticks * 1024 * 1024 / weight`
/// (rounded down, saturated).
///
/// The delta is the vruntime cost of running a `slice_ticks` slice at
/// `weight`: at equal vruntime, a shorter slice or a larger weight gives the
/// earlier deadline and therefore wins eligible deadline selection.
pub fn virtual_deadline(vruntime: u64, slice_ticks: u64, weight: u32) -> u64 {
    vruntime.saturating_add(vruntime_delta(slice_ticks, weight))
}

/// Ordering key of a queued entity: virtual runtime, virtual deadline, and the
/// enqueue sequence number used as a FIFO tie-breaker.
///
/// Derived ordering is lexicographic in field order: `vruntime`, then
/// `deadline`, then `seq`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VtimeKey {
    /// Virtual runtime in `ticks * NICE_0_WEIGHT` units, clamped to the floor.
    pub vruntime: u64,
    /// Virtual deadline in the same units as `vruntime`.
    pub deadline: u64,
    /// Monotonic enqueue sequence number; breaks full ties FIFO.
    pub seq: u64,
}

struct VtimeSlot<T> {
    weight: u32,
    entry: QueueEntry<T>,
}

/// EEVDF-lite run queue holding [`QueueEntry`] nodes ordered by
/// `(vruntime, deadline, seq)`.
///
/// Virtual time is tracked by a monotonic [`floor`](Self::floor): enqueues clamp
/// their `vruntime` up to the current floor so a long sleeper cannot wake with
/// a stale, far-behind vruntime, and [`dequeue`](Self::dequeue) advances the
/// floor to `max(floor, picked.vruntime)`.
///
/// Locking contract (same as [`crate::FifoRunQueue`]): predicates passed to
/// [`remove`](Self::remove) and
/// [`steal_back_matching`](Self::steal_back_matching) must not lock or allocate
/// when the caller protects the queue with a leaf lock. The queue's mutating
/// methods (`enqueue`, `dequeue`, `remove`, `cancel_key`,
/// `steal_back_matching`) allocate their `BTreeMap` bookkeeping and must not be
/// invoked from inside such a predicate.
pub struct VtimeQueue<T> {
    entries: BTreeMap<VtimeKey, VtimeSlot<T>>,
    floor: u64,
    next_seq: u64,
}

impl<T> VtimeQueue<T> {
    /// Creates an empty queue with floor 0 and sequence counter 0.
    pub fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            floor: 0,
            next_seq: 0,
        }
    }

    /// Number of queued entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no entries are queued.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Monotonic virtual-time floor, advanced when entries are dequeued; 0 for
    /// a fresh queue.
    pub fn floor(&self) -> u64 {
        self.floor
    }

    /// Smallest vruntime currently queued (the minimum of the queue).
    pub fn min_vruntime(&self) -> Option<u64> {
        self.entries.keys().next().map(|key| key.vruntime)
    }

    /// Advances the monotonic floor to at least `vruntime`.
    ///
    /// Used when the running task makes vruntime progress while no other
    /// task is queued (or at tick accounting): a later wakeup must not be
    /// placed far behind a task that ran alone for a long time.
    pub fn advance_floor(&mut self, vruntime: u64) {
        if vruntime > self.floor {
            self.floor = vruntime;
        }
    }

    /// Earliest deadline among all queued entries, eligible or not.
    pub fn min_deadline(&self) -> Option<u64> {
        self.entries.keys().map(|key| key.deadline).min()
    }

    /// Weighted-average vruntime `V` of all queued entities, or `None` when
    /// the queue is empty.
    ///
    /// `V = min + sum(weight * (vruntime - min)) / sum(weight)`, evaluated on
    /// offsets from the minimum vruntime so the `u128` products cannot overflow
    /// regardless of the absolute vruntime. If all weights are zero, `V` falls
    /// back to `min`.
    fn average_vruntime(&self) -> Option<u64> {
        let min_vruntime = self.entries.keys().next()?.vruntime;
        let mut weight_sum: u128 = 0;
        let mut weighted_offset_sum: u128 = 0;
        for (key, slot) in self.entries.iter() {
            let weight = u128::from(slot.weight);
            weight_sum += weight;
            weighted_offset_sum += weight * u128::from(key.vruntime - min_vruntime);
        }
        if weight_sum == 0 {
            return Some(min_vruntime);
        }
        let offset = weighted_offset_sum / weight_sum;
        Some(min_vruntime.saturating_add(offset.min(u128::from(u64::MAX)) as u64))
    }

    /// Earliest deadline among entries eligible under EEVDF, i.e. with
    /// `vruntime <= V` where `V` is the weighted-average vruntime.
    ///
    /// Applies the same eligibility rule as [`dequeue`](Self::dequeue) without
    /// modifying the queue, for wakeup preemption decisions. Entries with
    /// `vruntime > V` are ignored even if they hold the queue's earliest
    /// deadline. Returns `None` when the queue is empty or, defensively, if no
    /// entry is eligible (the minimum-vruntime entry is always eligible under
    /// normal arithmetic). Never advances [`floor`](Self::floor).
    pub fn min_eligible_deadline(&self) -> Option<u64> {
        let average = self.average_vruntime()?;
        self.entries
            .keys()
            .filter(|key| key.vruntime <= average)
            .map(|key| key.deadline)
            .min()
    }

    /// Enqueues `entry` at `vruntime` with the supplied `deadline` and
    /// `weight`, returning the key it is stored under.
    ///
    /// `vruntime` is clamped up to [`floor`](Self::floor); `deadline` is
    /// stored as supplied. A fresh monotonic `seq` is assigned as the final
    /// tie-breaker. `weight` is retained for the weighted-average selection in
    /// [`dequeue`](Self::dequeue).
    pub fn enqueue(
        &mut self,
        vruntime: u64,
        deadline: u64,
        weight: u32,
        entry: QueueEntry<T>,
    ) -> VtimeKey {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        let key = VtimeKey {
            vruntime: vruntime.max(self.floor),
            deadline,
            seq,
        };
        let replaced = self.entries.insert(key, VtimeSlot { weight, entry });
        debug_assert!(
            replaced.is_none(),
            "VtimeKey sequence wrapped into a live key"
        );
        key
    }

    /// Selects and removes the next entity to run under EEVDF-lite.
    ///
    /// 1. Compute `V`, the weighted-average vruntime of all queued entries.
    /// 2. Eligible entries have `vruntime <= V`; among them pick the smallest
    ///    `deadline`, breaking ties by `vruntime` and then `seq`.
    /// 3. If no entry is eligible (defensive: unreachable because the
    ///    minimum-vruntime entry always satisfies `vruntime <= V`), pick the
    ///    smallest-deadline entry with the same tie-breaks.
    /// 4. Advance `floor = max(floor, picked.vruntime)`.
    ///
    /// Returns the removed key and its [`QueueEntry`] node.
    pub fn dequeue(&mut self) -> Option<(VtimeKey, QueueEntry<T>)> {
        let average = self.average_vruntime()?;
        let pick = |queue: &Self, eligible_only: bool| {
            queue
                .entries
                .keys()
                .filter(|key| !eligible_only || key.vruntime <= average)
                .min_by_key(|key| (key.deadline, key.vruntime, key.seq))
                .copied()
        };
        let picked = pick(self, true).or_else(|| pick(self, false))?;
        let slot = self
            .entries
            .remove(&picked)
            .expect("picked key must be present in the queue");
        if picked.vruntime > self.floor {
            self.floor = picked.vruntime;
        }
        Some((picked, slot.entry))
    }

    /// Largest key among entries matching `pred`, without removing anything.
    /// Used by a group queue to pick the least urgent matching task across
    /// several per-group queues.
    pub fn max_matching_key(&self, mut pred: impl FnMut(&T) -> bool) -> Option<VtimeKey> {
        self.entries
            .iter()
            .filter_map(|(key, slot)| {
                if pred(slot.entry.value()) {
                    Some(*key)
                } else {
                    None
                }
            })
            .max()
    }

    /// Removes the first entry in key order (`(vruntime, deadline, seq)`) whose
    /// task matches `pred`, scanning linearly.
    ///
    /// Intended for affinity and exit cleanup. `pred` must not lock or
    /// allocate while the caller protects the queue with its leaf lock, and
    /// must not access this queue. Never advances [`floor`](Self::floor).
    pub fn remove(&mut self, mut pred: impl FnMut(&T) -> bool) -> Option<QueueEntry<T>> {
        let key = self.entries.iter().find_map(|(key, slot)| {
            if pred(slot.entry.value()) {
                Some(*key)
            } else {
                None
            }
        })?;
        let slot = self
            .entries
            .remove(&key)
            .expect("matched key must be present in the queue");
        Some(slot.entry)
    }

    /// Removes the entry stored under `key` in `O(log n)` time, returning its
    /// node if it was still queued.
    ///
    /// The key must equal the one returned by [`enqueue`](Self::enqueue)
    /// exactly: floor-clamped `vruntime`, `deadline`, and `seq`. Cancellation
    /// never advances [`floor`](Self::floor).
    pub fn cancel_key(&mut self, key: VtimeKey) -> Option<QueueEntry<T>> {
        self.entries.remove(&key).map(|slot| slot.entry)
    }

    /// Removes and returns the least urgent matching entry: the one with the
    /// largest `(vruntime, deadline, seq)` among entries whose task matches
    /// `pred` (linear scan).
    ///
    /// Queue-node stealing reuses the returned [`QueueEntry`] without copying
    /// the task. `pred` must not lock or allocate while the caller protects
    /// the queue with its leaf lock, and must not access this queue. Stealing
    /// never advances [`floor`](Self::floor).
    pub fn steal_back_matching(
        &mut self,
        mut pred: impl FnMut(&T) -> bool,
    ) -> Option<QueueEntry<T>> {
        let key = self
            .entries
            .iter()
            .filter_map(|(key, slot)| {
                if pred(slot.entry.value()) {
                    Some(*key)
                } else {
                    None
                }
            })
            .max()?;
        let slot = self
            .entries
            .remove(&key)
            .expect("stolen key must be present in the queue");
        Some(slot.entry)
    }
}

impl<T> Default for VtimeQueue<T> {
    fn default() -> Self {
        Self::new()
    }
}
