//! Child membership and wait claims are protected by the parent's PCB lock.
//! Event publication is protected by the child's PCB lock. Wait takes them in
//! parent -> child order; publishers release the child before notifying its parent.

use super::cpu_usage::CpuUsage;
use super::{current_process, current_task, manager, ProcessControlBlock, TaskControlBlock};
use alloc::{sync::{Arc, Weak}, vec};
use hx_abi::{Errno, SysResult};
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
        let parent = current_process();
        let owner = current_task().unwrap();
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
                || (options & WALL == 0 && (state.exit_signal != 17) != (options & WCLONE != 0))
            {
                return None;
            }
            has_child = true;
            if child.claim.is_some() && options & WNOWAIT == 0 {
                return None;
            }
            let event = state.child_events.snapshot(pid, state.uid, options)?;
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
        let token = crate::sync::register_event(&inner.child_waiters);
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
    let (retired, waiters) = {
        let mut inner = parent.inner_exclusive_access();
        let idx = inner.children.iter().position(|entry| {
            Arc::ptr_eq(&entry.process, child) && entry.claim == Some(claim)
        }).expect("the running waiter still owns the same child relation and event");
        let retired = if commit && event.kind == ChildEventKind::Exit {
            // Membership removal and accounting are the same commit. Failed
            // copyout and WNOWAIT never fold this snapshot into the parent.
            inner.waited_children_cpu += event.usage;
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
    waiters.wake_all(PollEvents::all());
}

/// Publish a change to the parent's selection predicate (e.g. a changed PGID).
/// The caller has dropped the child's PCB lock before taking the parent's.
pub(crate) fn wake_parent(parent: Option<Arc<ProcessControlBlock>>) {
    if let Some(parent) = parent {
        let waiters = parent.inner_exclusive_access().child_waiters.clone();
        waiters.wake_all(PollEvents::all());
    }
}
