//! Child membership and wait claims are protected by the parent's PCB lock.
//! Exit publication, auto-reap and reparenting take parent -> child PCB locks.
//! PID registry unlink and wait-queue broadcasts happen outside PCB locks.

use super::cpu_usage::CpuUsage;
use super::{current_task, manager, ProcessControlBlock, TaskControlBlock};
use crate::syscall::signal::{notify_child_exit, SIGCHLD};
use alloc::{sync::{Arc, Weak}, vec, vec::Vec};
use hx_abi::{Errno, SysResult};
use crate::sync::HxWaitQueue;
use hx_sync::PollEvents;

pub(crate) const WNOHANG: usize = 1;
pub(crate) const WNOWAIT: usize = 0x0100_0000;
pub(crate) const WNOTHREAD: usize = 0x2000_0000;
pub(crate) const WALL: usize = 0x4000_0000;
pub(crate) const WCLONE: usize = 0x8000_0000;

pub(crate) enum ChildSelector {
    Any,
    Pid(usize),
    Group(usize),
    CurrentGroup,
}

mod events;
pub(crate) use events::{ChildEvent, ChildEventKind, ChildEvents, WCONTINUED, WEXITED, WSTOPPED};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Claim {
    owner: usize, // address of the running, strongly held TCB; not a Linux TID
    seq: u64,
}

pub(super) struct ChildRef {
    pub(super) process: Arc<ProcessControlBlock>,
    creator: Weak<TaskControlBlock>,
    claim: Option<Claim>,
}

impl ChildRef {
    pub(super) fn new(process: Arc<ProcessControlBlock>, creator: &Arc<TaskControlBlock>) -> Self {
        Self { process, creator: Arc::downgrade(creator), claim: None }
    }

    pub(super) fn adopt(&mut self, reaper: Option<&Arc<TaskControlBlock>>) {
        // Reparenting runs after the last thread of the old parent exits.
        // A wait claim cannot survive a scheduling point, let alone its owner.
        assert!(self.claim.is_none());
        self.creator = reaper.map_or_else(Weak::new, Arc::downgrade);
    }
}

/// Publish an exit or remove the wait relation, never both. Reading the
/// child first only acquires a *candidate* parent: adoption may win before
/// we can take that parent's lock. It changes both links under the PCB locks.
pub(super) fn publish_child_exit(process: &Arc<ProcessControlBlock>, status: i32) {
    let pid = process.getpid();
    let (retired, waiters, sighand) = loop {
        let parent = process.inner_exclusive_access().parent.as_ref().and_then(Weak::upgrade)
            .expect("non-init exiting process has a parent until exit publication");
        let mut owner = parent.inner_exclusive_access();
        let mut state = process.inner_exclusive_access();
        if !matches!(&state.parent, Some(link) if link.as_ptr() == Arc::as_ptr(&parent)) {
            continue;
        }
        let idx = owner.children.iter().position(|child| Arc::ptr_eq(&child.process, process))
            .expect("exit publication has a live child relation");
        state.is_zombie = true;
        state.signal_pending = 0;
        state.signal_info.clear();
        let sighand = state.sighand.take();
        let retired = if notify_child_exit(&mut owner, state.exit_signal, pid, status) {
            process.mark_reaped();
            Some(owner.children.remove(idx))
        } else {
            let uid = state.leader_cred.uid;
            let usage = state.retired_cpu + state.waited_children_cpu;
            state.child_events.publish_exit(status, uid, usage);
            None
        };
        break (retired, owner.child_waiters.clone(), sighand);
    };
    drop(sighand);
    if let Some(retired) = retired {
        manager::retire_process(&retired.process);
    }
    wake_child_waiters(waiters);
}

/// The last thread has exited, so no child can be added and no wait claim
/// from this parent can survive. Transfer the relations under init -> old
/// parent -> child locks so exit publication never sees a detached child.
pub(super) fn reparent_children(
    process: &Arc<ProcessControlBlock>, init: &Arc<ProcessControlBlock>,
) -> Vec<(Arc<ProcessControlBlock>, usize)> {
    if process.inner_exclusive_access().children.is_empty() {
        return Vec::new();
    }
    let mut pdeath_targets = Vec::new();
    let mut retired = Vec::new();
    let waiters = {
        let mut reaper = init.inner_exclusive_access();
        let mut old = process.inner_exclusive_access();
        let creator = reaper.tasks.iter().flatten().find(|task| {
            task.inner_exclusive_access().exit_code.is_none()
        }).cloned();
        for mut relation in core::mem::take(&mut old.children) {
            let child = &relation.process;
            let zombie = {
                let mut state = child.inner_exclusive_access();
                state.parent = Some(Arc::downgrade(init));
                state.exit_signal = SIGCHLD;
                if !state.is_zombie && state.pdeathsig != 0 {
                    pdeath_targets.push((Arc::clone(child), state.pdeathsig as usize));
                }
                state.child_events.snapshot(child.getpid(), state.leader_cred.uid, WEXITED)
            };
            // A zombie kept by its old parent now reports to init. Apply
            // init's policy only at adoption, not retroactively on sigaction.
            if let Some(event) = zombie {
                if notify_child_exit(&mut reaper, SIGCHLD, event.pid, event.status) {
                    child.mark_reaped();
                    retired.push(relation);
                    continue;
                }
            }
            relation.adopt(creator.as_ref());
            reaper.children.push(relation);
        }
        reaper.child_waiters.clone()
    };
    for relation in retired {
        manager::retire_process(&relation.process);
    }
    wake_child_waiters(waiters);
    pdeath_targets
}

/// `prepare` may fault/schedule, before acquiring any claim. `copyout` must be
/// resident-only and must not schedule or run an exit check. It may fail if the
/// Mm changed since preparation; finish that claim explicitly on both paths.
/// No family, registry or PCB lock is held during either callback.
pub(crate) fn wait_for_child(
    selector: ChildSelector,
    options: usize,
    prepare: impl Fn(bool) -> SysResult<()>,
    copyout: impl FnOnce(Option<ChildEvent>) -> SysResult<()>,
) -> SysResult<Option<ChildEvent>> {
    crate::console::flush_current_tty();
    let mut interrupted = false;
    let mut prepared = None;
    loop {
        let owner = current_task().unwrap();
        let parent = owner.process.upgrade().unwrap();
        let mut inner = parent.inner_exclusive_access();
        let pgid = inner.pgid.0;
        let mut has_child = false;
        let selected = inner.children.iter_mut().find_map(|child| {
            let pid = child.process.getpid();
            if matches!(selector, ChildSelector::Pid(want) if pid != want)
                || (options & WNOTHREAD != 0 && child.creator.as_ptr() != Arc::as_ptr(&owner))
            {
                return None;
            }
            let state = child.process.inner_exclusive_access();
            let group = match selector {
                ChildSelector::Group(group) => Some(group),
                ChildSelector::CurrentGroup => Some(pgid),
                _ => None,
            };
            if group.map_or(false, |group| state.pgid.0 != group)
                || (options & WALL == 0 && (state.exit_signal != SIGCHLD) != (options & WCLONE != 0))
            {
                return None;
            }
            has_child = true;
            if child.claim.is_some() && options & WNOWAIT == 0 {
                return None;
            }
            let event = state.child_events.snapshot(pid, state.leader_cred.uid, options)?;
            let delivery = if options & WNOWAIT == 0 && matches!(prepared, Some((true, Ok(())))) {
                let claim = Claim { owner: Arc::as_ptr(&owner) as usize, seq: event.seq };
                child.claim = Some(claim);
                Some((Arc::clone(&child.process), claim))
            } else {
                None
            };
            Some((event, delivery))
        });

        if !has_child {
            return Err(Errno::ECHILD);
        }
        if selected.is_some() || options & WNOHANG != 0 {
            let has_event = selected.is_some();
            let Some((_, result)) = prepared.filter(|(was_ready, _)| *was_ready == has_event) else {
                // Do not carry references or an index across the fault-in.
                drop(inner);
                drop(owner);
                drop(parent);
                prepared = Some((has_event, prepare(has_event)));
                continue;
            };
            result?;
            let (event, delivery) = selected.map_or((None, None), |(event, delivery)| (Some(event), delivery));
            drop(inner);
            let result = copyout(event);
            if let Some((child, claim)) = delivery {
                finish_claim(&parent, &child, claim, event.unwrap(), result.is_ok());
            }
            return result.map(|()| event);
        }
        if interrupted {
            return Err(Errno::EINTR);
        }
        // Most children never wait themselves. Allocate a queue only
        // on the first blocking wait, still under the predicate lock.
        let queue = inner.child_waiters.get_or_insert_with(HxWaitQueue::new);
        let token = crate::sync::register_event(queue);
        drop(inner);
        drop(owner);
        drop(parent);
        prepared = None;
        // Child exit can queue a signal as well as make an event ready. Check
        // the predicate again before returning an interrupted wait.
        match crate::sync::park_registered(vec![token], None) {
            Err(Errno::EINTR) => interrupted = true,
            result => result?,
        }
    }
}

fn finish_claim(
    parent: &ProcessControlBlock,
    child: &Arc<ProcessControlBlock>,
    claim: Claim,
    event: ChildEvent,
    commit: bool,
) {
    #[cfg(feature = "process_probe")]
    super::probe::record("wait", event.pid, event.seq, if commit { 0 } else { -14 });
    let (retired, waiters) = {
        let mut inner = parent.inner_exclusive_access();
        let Some(idx) = inner.children.iter().position(|entry| Arc::ptr_eq(&entry.process, child)) else {
            // A stop/continue report already in copyout may race an automatic
            // reap. The reserved snapshot is still valid, but has no slot to
            // acknowledge. An exit claim itself can never be auto-reaped.
            assert!(event.kind != ChildEventKind::Exit && child.is_reaped());
            return;
        };
        assert!(inner.children[idx].claim == Some(claim));
        let retired = if commit && event.kind == ChildEventKind::Exit {
            // Membership removal and accounting are the same commit. Failed
            // copyout and WNOWAIT never fold this snapshot into the parent.
            inner.waited_children_cpu += event.usage;
            child.mark_reaped();
            Some(inner.children.remove(idx))
        } else {
            if commit {
                // The old snapshot was reserved, but a newer stop/continue or
                // exit may now be pending. Never acknowledge that new event.
                child.inner_exclusive_access().child_events.consume_job(claim.seq);
            }
            inner.children[idx].claim = None;
            None
        };
        (retired, inner.child_waiters.clone())
    };
    if let Some(retired) = retired {
        manager::retire_process(&retired.process);
    }
    // A waiter may now need to return ECHILD, or consume an event that was
    // hidden by the in-flight claim (including after a failed copyout).
    wake_child_waiters(waiters);
}

pub(crate) fn wake_child_waiters(queue: Option<HxWaitQueue>) {
    if let Some(queue) = queue {
        queue.wake_all(PollEvents::all());
    }
}

/// Publish a change to the parent's selection predicate (e.g. a changed PGID).
/// The caller has dropped the child's PCB lock before taking the parent's.
pub(crate) fn wake_parent(parent: Option<Arc<ProcessControlBlock>>) {
    if let Some(parent) = parent {
        let waiters = parent.inner_exclusive_access().child_waiters.clone();
        wake_child_waiters(waiters);
    }
}
