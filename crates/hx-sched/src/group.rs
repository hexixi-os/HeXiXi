//! Two-level weighted fair group run queue (root -> group -> task).
//!
//! Group entities live in a top-level EEVDF [`VtimeQueue`] keyed by the group
//! id; each group owns a task-level [`VtimeQueue`]. The active group (the one
//! whose task is currently running on this CPU) is removed from the top queue
//! and its virtual runtime is charged through [`GroupQueue::charge_active`].
//! On [`GroupQueue::clear_active`] it is reinserted with a fresh deadline if
//! it still has queued tasks. Group weights therefore determine the share of
//! CPU between groups, while task weights determine the share inside a group.
//!
//! Locking contract (same as [`VtimeQueue`]): predicates passed to `remove` and
//! `steal_back_matching` must not lock or allocate while the caller holds its
//! leaf lock, and must not access the queue.

use crate::fair::{charge_vruntime, virtual_deadline, VtimeKey, VtimeQueue};
use crate::QueueEntry;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// Result of selecting one task from a [`GroupQueue`].
pub struct GroupPick<T> {
    pub group: u64,
    pub group_deadline: u64,
    pub task_key: VtimeKey,
    pub entry: QueueEntry<T>,
}

struct GroupState<T> {
    weight: u32,
    slice_ticks: u64,
    vruntime: u64,
    deadline: u64,
    top_key: Option<VtimeKey>,
    tasks: VtimeQueue<T>,
}

/// Root -> group -> task weighted fair queue.
pub struct GroupQueue<T> {
    groups: BTreeMap<u64, GroupState<T>>,
    top: VtimeQueue<u64>,
    active: Option<u64>,
    active_deadline: u64,
    total: usize,
}

impl<T> GroupQueue<T> {
    pub fn new() -> Self {
        Self {
            groups: BTreeMap::new(),
            top: VtimeQueue::new(),
            active: None,
            active_deadline: 0,
            total: 0,
        }
    }

    /// Total number of queued tasks (including the active group's queued
    /// tasks, but not the currently running task, which was dequeued).
    pub fn len(&self) -> usize {
        self.total
    }

    pub fn is_empty(&self) -> bool {
        self.total == 0
    }

    /// Virtual-time floor of the top-level group queue.
    pub fn floor(&self) -> u64 {
        self.top.floor()
    }

    /// Number of groups currently waiting in the top-level queue.
    pub fn top_len(&self) -> usize {
        self.top.len()
    }

    fn insert_top(&mut self, group: u64) {
        let Self { groups, top, .. } = self;
        let state = match groups.get_mut(&group) {
            Some(state) => state,
            None => return,
        };
        if state.top_key.is_some() {
            return;
        }
        let deadline = virtual_deadline(state.vruntime, state.slice_ticks, state.weight);
        let key = top.enqueue(
            state.vruntime,
            deadline,
            state.weight,
            QueueEntry::new(group),
        );
        state.vruntime = key.vruntime;
        state.deadline = key.deadline;
        state.top_key = Some(key);
    }

    fn cleanup_group(&mut self, group: u64) {
        let remove = match self.groups.get(&group) {
            Some(state) => state.tasks.is_empty() && self.active != Some(group),
            None => false,
        };
        if !remove {
            return;
        }
        if let Some(state) = self.groups.get(&group) {
            if let Some(key) = state.top_key {
                self.top.cancel_key(key);
            }
        }
        self.groups.remove(&group);
    }

    /// Enqueues a task into `group`. See the module docs for the meaning of
    /// `group_weight` and `group_slice_ticks`. The group is created on demand
    /// and is not duplicated in the top queue when it is active or already
    /// queued.
    pub fn enqueue(
        &mut self,
        group: u64,
        group_weight: u32,
        group_slice_ticks: u64,
        vruntime: u64,
        deadline: u64,
        weight: u32,
        entry: QueueEntry<T>,
    ) -> VtimeKey {
        let active = self.active;
        let state = self.groups.entry(group).or_insert_with(|| GroupState {
            weight: group_weight.max(1),
            slice_ticks: group_slice_ticks.max(1),
            vruntime: 0,
            deadline: 0,
            top_key: None,
            tasks: VtimeQueue::new(),
        });
        state.weight = group_weight.max(1);
        state.slice_ticks = group_slice_ticks.max(1);
        // Keep the task's requested slice length when its vruntime is clamped
        // up to the per-group task floor.
        let floor = state.tasks.floor();
        let effective_vruntime = vruntime.max(floor);
        let effective_deadline = deadline.saturating_add(effective_vruntime - vruntime);
        let key = state
            .tasks
            .enqueue(effective_vruntime, effective_deadline, weight, entry);
        self.total += 1;
        if active != Some(group) && state.top_key.is_none() {
            self.insert_top(group);
        }
        key
    }

    /// Selects the next group and task. Marks the group active; it is removed
    /// from the top queue until [`clear_active`](Self::clear_active).
    pub fn dequeue(&mut self) -> Option<GroupPick<T>> {
        loop {
            let (group_key, node) = self.top.dequeue()?;
            let group = *node.value();
            let state = match self.groups.get_mut(&group) {
                Some(state) => state,
                None => continue,
            };
            state.top_key = None;
            state.vruntime = group_key.vruntime;
            state.deadline = group_key.deadline;
            if state.tasks.is_empty() {
                self.groups.remove(&group);
                continue;
            }
            let (task_key, entry) = state.tasks.dequeue().expect("non-empty group queue");
            self.total = self.total.saturating_sub(1);
            self.active = Some(group);
            self.active_deadline = group_key.deadline;
            return Some(GroupPick {
                group,
                group_deadline: group_key.deadline,
                task_key,
                entry,
            });
        }
    }

    /// Called when the running task leaves the CPU. Reinserts the active group
    /// with a fresh deadline if it still has queued tasks; drops empty groups.
    pub fn clear_active(&mut self) -> Option<u64> {
        let group = self.active.take()?;
        self.active_deadline = 0;
        let has_tasks = self
            .groups
            .get(&group)
            .map_or(false, |state| !state.tasks.is_empty());
        if has_tasks {
            self.insert_top(group);
        }
        // An empty active group keeps its charged virtual runtime so the
        // running task can be requeued (preemption) or a later task can reuse
        // the group's accounting. Empty non-active groups are cleaned up by
        // remove/cancel/steal/dequeue.
        Some(group)
    }

    /// Charges the active group's virtual runtime for `delta_ticks`.
    pub fn charge_active(&mut self, delta_ticks: u64) {
        if let Some(group) = self.active {
            if let Some(state) = self.groups.get_mut(&group) {
                state.vruntime = charge_vruntime(state.vruntime, delta_ticks, state.weight);
            }
        }
    }

    pub fn active_group(&self) -> Option<u64> {
        self.active
    }

    /// Activate a group for a task that was stolen from another CPU. The local
    /// queue may not have seen the group before; create its state on demand.
    /// If the group was waiting in the local top queue, remove that duplicate
    /// entry while it is active.
    pub fn activate_external(&mut self, group: u64, weight: u32, slice_ticks: u64) -> u64 {
        let weight = weight.max(1);
        let slice_ticks = slice_ticks.max(1);
        let (deadline, top_key) = match self.groups.get_mut(&group) {
            Some(state) => {
                state.weight = weight;
                state.slice_ticks = slice_ticks;
                (
                    virtual_deadline(state.vruntime, slice_ticks, weight),
                    state.top_key.take(),
                )
            }
            None => {
                let deadline = virtual_deadline(0, slice_ticks, weight);
                self.groups.insert(
                    group,
                    GroupState {
                        weight,
                        slice_ticks,
                        vruntime: 0,
                        deadline,
                        top_key: None,
                        tasks: VtimeQueue::new(),
                    },
                );
                (deadline, None)
            }
        };
        if let Some(key) = top_key {
            self.top.cancel_key(key);
        }
        self.active = Some(group);
        self.active_deadline = deadline;
        deadline
    }

    pub fn active_deadline(&self) -> u64 {
        self.active_deadline
    }

    /// Earliest deadline among eligible groups in the top queue (the active
    /// group is not in the top queue).
    pub fn min_eligible_deadline(&self) -> Option<u64> {
        self.top.min_eligible_deadline()
    }

    /// Earliest eligible task deadline within one group's task queue.
    pub fn min_task_deadline(&self, group: u64) -> Option<u64> {
        self.groups
            .get(&group)
            .and_then(|state| state.tasks.min_eligible_deadline())
    }

    /// CFS min_vruntime-style floor update for the active group's task queue:
    /// the floor tracks the minimum of the running task and any queued peer,
    /// so a long-running task cannot leave a stale floor that lets a later
    /// wakeup steal a large lead. No-op for unknown or inactive groups.
    pub fn advance_task_floor(&mut self, group: u64, vruntime: u64) {
        if self.active != Some(group) {
            return;
        }
        let state = match self.groups.get_mut(&group) {
            Some(state) => state,
            None => return,
        };
        let target = match state.tasks.min_vruntime() {
            Some(queued) => vruntime.min(queued),
            None => vruntime,
        };
        state.tasks.advance_floor(target);
    }

    pub fn task_min_vruntime(&self, group: u64) -> Option<u64> {
        self.groups
            .get(&group)
            .and_then(|state| state.tasks.min_vruntime())
    }

    /// Removes the first matching task across all groups (including queued
    /// tasks of the active group) and cleans up an emptied group.
    pub fn remove(&mut self, mut pred: impl FnMut(&T) -> bool) -> Option<QueueEntry<T>> {
        let ids: Vec<u64> = self.groups.keys().copied().collect();
        let mut removed = None;
        let mut removed_group = None;
        for group in ids {
            let found = self
                .groups
                .get_mut(&group)
                .and_then(|state| state.tasks.remove(|task| pred(task)));
            if let Some(entry) = found {
                removed = Some(entry);
                removed_group = Some(group);
                break;
            }
        }
        if let Some(group) = removed_group {
            self.total = self.total.saturating_sub(1);
            self.cleanup_group(group);
        }
        removed
    }

    /// O(log n) task removal by key from a specific group.
    pub fn cancel_key(&mut self, group: u64, key: VtimeKey) -> Option<QueueEntry<T>> {
        let entry = self.groups.get_mut(&group)?.tasks.cancel_key(key)?;
        self.total = self.total.saturating_sub(1);
        self.cleanup_group(group);
        Some(entry)
    }

    /// Removes the least urgent matching task (largest task key) across all
    /// groups, including queued tasks of the active group.
    pub fn steal_back_matching(
        &mut self,
        mut pred: impl FnMut(&T) -> bool,
    ) -> Option<QueueEntry<T>> {
        let mut best: Option<(VtimeKey, u64)> = None;
        for (&group, state) in self.groups.iter() {
            if let Some(key) = state.tasks.max_matching_key(&mut pred) {
                if best.map_or(true, |(best_key, _)| key > best_key) {
                    best = Some((key, group));
                }
            }
        }
        let (key, group) = best?;
        let entry = self.groups.get_mut(&group)?.tasks.cancel_key(key)?;
        self.total = self.total.saturating_sub(1);
        self.cleanup_group(group);
        Some(entry)
    }

    pub fn group_weight(&self, group: u64) -> Option<u32> {
        self.groups.get(&group).map(|state| state.weight)
    }

    pub fn group_task_count(&self, group: u64) -> usize {
        self.groups.get(&group).map_or(0, |state| state.tasks.len())
    }
}

impl<T> Default for GroupQueue<T> {
    fn default() -> Self {
        Self::new()
    }
}
