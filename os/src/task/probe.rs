//! Diagnostic builds only. The test init may arm one failure on its own
//! running task. Children and exec siblings never inherit an armed site.
use super::{current_process, current_task};
use crate::sync::IrqSpinLock;
use core::sync::atomic::{AtomicUsize, Ordering};
use hx_abi::{Errno, SysResult};

pub(super) const STACK: usize = 1;
pub(crate) const CONTEXT: usize = 2;
pub(super) const PUBLISH: usize = 3;
pub(super) const PAIR: usize = 4;
pub(super) const INSTALL: usize = 5;

pub(super) struct TaskProbe {
    id: usize,
    site: AtomicUsize,
}

impl TaskProbe {
    pub(super) fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            site: AtomicUsize::new(0),
        }
    }
}

#[derive(Clone, Copy)]
struct Event {
    cpu: usize,
    task: usize,
    pid: usize,
    tid: usize,
    op: &'static str,
    object: usize,
    generation: u64,
    result: isize,
}

const SIZE: usize = 128;
struct History {
    entries: [Option<Event>; SIZE],
    next: usize,
}

// Never call out to process, allocator or console code while holding this lock.
static HISTORY: IrqSpinLock<History> = IrqSpinLock::new_leveled(
    History {
        entries: [None; SIZE],
        next: 0,
    },
    7,
    "Process trace",
);

pub(super) fn record(op: &'static str, object: usize, generation: u64, result: isize) {
    let Some(task) = current_task() else { return };
    let Some(group) = task.process.upgrade() else { return };
    let event = Event {
        cpu: crate::arch::hart_id(),
        task: task.probe.id,
        pid: group.getpid(),
        tid: task.linux_tid(),
        op,
        object,
        generation,
        result,
    };
    let mut history = HISTORY.lock();
    let slot = history.next % SIZE;
    history.entries[slot] = Some(event);
    history.next = history.next.wrapping_add(1);
}

pub(crate) fn fail(site: usize) -> bool {
    let Some(task) = current_task() else { return false };
    let armed = task
        .probe
        .site
        .compare_exchange(site, 0, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok();
    if armed {
        record("fail", site, 0, Errno::ENOMEM.as_neg_isize());
    }
    armed
}

pub(crate) fn control(op: usize, arg: usize) -> SysResult {
    let group = current_process();
    if group.getpid() != super::IDLE_PID {
        return Err(Errno::EPERM);
    }
    match op {
        0 if (STACK..=INSTALL).contains(&arg) => current_task()
            .unwrap()
            .probe
            .site
            .compare_exchange(0, arg, Ordering::Relaxed, Ordering::Relaxed)
            .map_err(|_| Errno::EBUSY),
        1 => Ok(super::id::live_ids()),
        2 => Ok(super::id::live_stacks()),
        3 => Ok(super::current_mm().lock().memory_set.context_count()),
        4 => Ok(super::current_files().occupied()),
        5 => Ok(super::manager::PID2PCB.read().len()),
        6 => Ok(group.inner_exclusive_access().children.len()),
        7 => {
            // Bound console traffic. Copy each record before printing.
            let end = HISTORY.lock().next;
            for i in end.saturating_sub(SIZE)..end {
                let event = HISTORY.lock().entries[i % SIZE];
                if let Some(e) = event {
                    println!(
                        "[process] cpu={} task={} pid={} tid={} op={} id={} gen={} rc={}",
                        e.cpu, e.task, e.pid, e.tid, e.op, e.object, e.generation, e.result
                    );
                }
            }
            Ok(end)
        }
        _ => Err(Errno::EINVAL),
    }
}
