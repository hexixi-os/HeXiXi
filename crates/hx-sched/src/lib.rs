#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod fair;
pub mod group;

pub use fair::{
    charge_vruntime, nice_to_weight, virtual_deadline, VtimeKey, VtimeQueue, MAX_NICE, MIN_NICE,
    NICE_0_WEIGHT,
};
pub use group::{GroupPick, GroupQueue};

use alloc::collections::LinkedList;
use core::mem;

/// Allocates a single queue node that can travel between queues without reallocating.
pub struct QueueEntry<T>(LinkedList<T>);

impl<T> QueueEntry<T> {
    pub fn new(value: T) -> Self {
        let mut node = LinkedList::new();
        node.push_back(value);
        Self(node)
    }

    pub fn value(&self) -> &T {
        self.0.front().unwrap()
    }

    pub fn value_mut(&mut self) -> &mut T {
        self.0.front_mut().unwrap()
    }
}

/// Queue mutations transfer ownership of nodes. Predicates must not lock or allocate
/// when the caller protects its queue with a leaf lock.
pub trait RunQueue<T> {
    fn enqueue(&mut self, entry: QueueEntry<T>);
    fn dequeue(&mut self) -> Option<QueueEntry<T>>;
    fn remove(&mut self, pred: impl FnMut(&T) -> bool) -> Option<QueueEntry<T>>;
    fn steal_back_matching(&mut self, pred: impl FnMut(&T) -> bool) -> Option<QueueEntry<T>>;
    fn len(&self) -> usize;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

pub struct FifoRunQueue<T>(LinkedList<T>);

impl<T> FifoRunQueue<T> {
    pub const fn new() -> Self {
        Self(LinkedList::new())
    }

    fn detach(&mut self, index: usize) -> QueueEntry<T> {
        let mut entry = self.0.split_off(index);
        self.0.append(&mut entry.split_off(1));
        QueueEntry(entry)
    }
}

impl<T> Default for FifoRunQueue<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> RunQueue<T> for FifoRunQueue<T> {
    fn enqueue(&mut self, mut entry: QueueEntry<T>) {
        self.0.append(&mut entry.0);
    }

    fn dequeue(&mut self) -> Option<QueueEntry<T>> {
        if self.is_empty() {
            return None;
        }
        let rest = self.0.split_off(1);
        Some(QueueEntry(mem::replace(&mut self.0, rest)))
    }

    fn remove(&mut self, pred: impl FnMut(&T) -> bool) -> Option<QueueEntry<T>> {
        let index = self.0.iter().position(pred)?;
        Some(self.detach(index))
    }

    fn steal_back_matching(&mut self, pred: impl FnMut(&T) -> bool) -> Option<QueueEntry<T>> {
        let index = self.0.iter().rposition(pred)?;
        Some(self.detach(index))
    }

    fn len(&self) -> usize {
        self.0.len()
    }
}

/// Per-CPU policy driven by monotonically increasing, wrapping hardware ticks.
pub trait Scheduler {
    fn on_dispatch(&mut self, now: usize);
    fn on_tick(&self, now: usize) -> bool;
}

pub struct RoundRobin {
    dispatch_tick: usize,
    slice_ticks: usize,
}

impl RoundRobin {
    pub const fn new(slice_ticks: usize) -> Self {
        Self {
            dispatch_tick: 0,
            slice_ticks,
        }
    }
}

impl Scheduler for RoundRobin {
    fn on_dispatch(&mut self, now: usize) {
        self.dispatch_tick = now;
    }

    fn on_tick(&self, now: usize) -> bool {
        now.wrapping_sub(self.dispatch_tick) >= self.slice_ticks
    }
}

/// Selects the least loaded eligible CPU, with a one-task locality allowance
/// when all eligible CPUs already have work.
pub fn select_cpu(
    mut eligible: usize,
    last_cpu: usize,
    mut load: impl FnMut(usize) -> usize,
) -> Option<usize> {
    if eligible == 0 {
        return None;
    }
    let mut best = None;
    let mut last_load = None;
    while eligible != 0 {
        let cpu = eligible.trailing_zeros() as usize;
        eligible &= eligible - 1;
        let cpu_load = load(cpu);
        if best.map_or(true, |(_, best_load)| cpu_load < best_load) {
            best = Some((cpu, cpu_load));
        }
        if cpu == last_cpu {
            last_load = Some(cpu_load);
        }
    }
    let (best_cpu, best_load) = best.unwrap();
    let allowance = usize::from(best_load != 0);
    Some(
        if last_load.map_or(false, |value| value <= best_load.saturating_add(allowance)) {
            last_cpu
        } else {
            best_cpu
        },
    )
}
