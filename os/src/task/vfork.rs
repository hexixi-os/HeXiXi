//! One completion per CLONE_VFORK creation, independent of PID and Mm lifetime.
use crate::sync::{park_until_termination, register_event, HxWaitQueue, PollEvents, WaitToken};
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, Ordering};
use hx_abi::SysResult;

pub(crate) struct VforkCompletion {
    done: AtomicBool,
    waiters: HxWaitQueue,
}

pub(crate) struct VforkWait {
    completion: Arc<VforkCompletion>,
    initial: WaitToken,
}

impl VforkCompletion {
    pub(crate) fn register() -> (Arc<Self>, VforkWait) {
        let completion = Arc::new(Self {
            done: AtomicBool::new(false),
            waiters: HxWaitQueue::new(),
        });
        // Register the calling task before the child can become runnable.
        let initial = register_event(&completion.waiters);
        let waiter = VforkWait {
            completion: completion.clone(),
            initial,
        };
        (completion, waiter)
    }

    pub(super) fn complete(&self) {
        if !self.done.swap(true, Ordering::AcqRel) {
            self.waiters.wake_all(PollEvents::all());
        }
    }
}

impl VforkWait {
    pub(crate) fn wait(self) -> SysResult<()> {
        let Self {
            completion,
            initial: mut token,
        } = self;
        // Register before checking the latch. A racing completion either sets
        // the latch first or provides a wake permit before/after park.
        while !completion.done.load(Ordering::Acquire) {
            park_until_termination(token)?;
            token = register_event(&completion.waiters);
        }
        Ok(())
    }
}
