//! Lightweight CPU scheduling groups with `cpu.weight`-style shares.
//!
//! This is a minimal in-kernel group interface (not a cgroupfs). Groups are
//! flat children of the root group (id 0); tasks inherit their parent's group
//! across fork/clone and keep it across exec. Each group has a weight in
//! 1..=10000 (default 100); weights are applied by the per-CPU `GroupQueue`
//! as group-entity weights, so a group's total CPU share is proportional to
//! its weight regardless of how many runnable tasks it contains.
//!
//! Control is privileged (euid 0 or CAP_SYS_NICE) and goes through the custom
//! `sched_group` syscall (1050) because this kernel has no cgroup filesystem:
//!   op 0: create(weight) -> gid
//!   op 1: attach(tid, gid)   (tid 0 = self)
//!   op 2: set_weight(gid, weight)
//!   op 3: destroy(gid)       (fails EBUSY while members exist)
//!   op 4: get(tid) -> gid
//!   op 5: attach(tid, 0)     (move back to root)

use super::TaskControlBlock;
use crate::sync::IrqSpinLock;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use hx_abi::{Errno, SysResult};
use lazy_static::lazy_static;

pub(crate) const ROOT_GROUP: u64 = 0;
pub(crate) const DEFAULT_WEIGHT: u32 = 100;
pub(crate) const MIN_WEIGHT: u32 = 1;
pub(crate) const MAX_WEIGHT: u32 = 10_000;

struct GroupEntry {
    weight: u32,
    members: usize,
}

fn initial_groups() -> BTreeMap<u64, GroupEntry> {
    let mut map = BTreeMap::new();
    map.insert(ROOT_GROUP, GroupEntry { weight: DEFAULT_WEIGHT, members: 0 });
    map
}

lazy_static! {
    static ref GROUPS: IrqSpinLock<BTreeMap<u64, GroupEntry>> =
        IrqSpinLock::new_leveled(initial_groups(), 7, "Scheduler groups");
}

static NEXT_GROUP: AtomicU64 = AtomicU64::new(1);

fn validate_weight(weight: u32) -> SysResult<()> {
    if (MIN_WEIGHT..=MAX_WEIGHT).contains(&weight) {
        Ok(())
    } else {
        Err(Errno::EINVAL)
    }
}

/// Current weight of a group; unknown ids fall back to the root weight.
pub(crate) fn weight(gid: u64) -> u32 {
    GROUPS
        .lock()
        .get(&gid)
        .map(|entry| entry.weight)
        .unwrap_or(DEFAULT_WEIGHT)
}

pub(crate) fn create(weight: u32) -> SysResult<u64> {
    validate_weight(weight)?;
    let gid = NEXT_GROUP.fetch_add(1, Ordering::Relaxed);
    if gid == ROOT_GROUP || gid == u64::MAX {
        return Err(Errno::ENOSPC);
    }
    GROUPS.lock().insert(gid, GroupEntry { weight, members: 0 });
    Ok(gid)
}

pub(crate) fn set_weight(gid: u64, weight: u32) -> SysResult<()> {
    validate_weight(weight)?;
    let mut groups = GROUPS.lock();
    match groups.get_mut(&gid) {
        Some(entry) => {
            entry.weight = weight;
            Ok(())
        }
        None => Err(Errno::EINVAL),
    }
}

pub(crate) fn destroy(gid: u64) -> SysResult<()> {
    if gid == ROOT_GROUP {
        return Err(Errno::EINVAL);
    }
    let mut groups = GROUPS.lock();
    match groups.get(&gid) {
        Some(entry) if entry.members != 0 => Err(Errno::EBUSY),
        Some(_) => {
            groups.remove(&gid);
            Ok(())
        }
        None => Err(Errno::EINVAL),
    }
}

/// Move `task` into `gid`, updating both group member counts. Root always
/// exists; unknown groups are rejected with EINVAL.
pub(crate) fn join(task: &Arc<TaskControlBlock>, gid: u64) -> SysResult<()> {
    let mut inner = task.inner_exclusive_access();
    let old = inner.sched_group;
    if old == gid {
        return Ok(());
    }
    let mut groups = GROUPS.lock();
    if !groups.contains_key(&gid) {
        return Err(Errno::EINVAL);
    }
    if let Some(entry) = groups.get_mut(&old) {
        entry.members = entry.members.saturating_sub(1);
    }
    if let Some(entry) = groups.get_mut(&gid) {
        entry.members = entry.members.saturating_add(1);
    }
    inner.sched_group = gid;
    drop(groups);
    drop(inner);
    // A queued task must be re-keyed into the new group's fair queue.
    super::manager::reschedule_task(task);
    Ok(())
}

/// Decrement the member count when a task exits (or is recycled).
pub(crate) fn leave(task: &TaskControlBlock) {
    let gid = task.inner_exclusive_access().sched_group;
    if let Some(entry) = GROUPS.lock().get_mut(&gid) {
        entry.members = entry.members.saturating_sub(1);
    }
}

pub(crate) fn group_of(task: &TaskControlBlock) -> u64 {
    task.inner_exclusive_access().sched_group
}

pub(crate) fn snapshot() -> Vec<u8> {
    let groups = GROUPS.lock();
    let mut out = alloc::string::String::new();
    for (&gid, entry) in groups.iter() {
        out.push_str(&alloc::format!(
            "group={} weight={} members={}\n",
            gid, entry.weight, entry.members
        ));
    }
    out.into_bytes()
}
