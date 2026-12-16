use alloc::sync::Arc;
use hx_abi::SignalAction;
use crate::sync::IrqSpinLock;

const SA_RESETHAND: usize = 0x80000000;
const SIG_IGN: usize = 1;

/// Signal dispositions only. The binding is common to a thread group:
/// CLONE_THREAD requires CLONE_SIGHAND and exec replaces it after de-threading.
/// Separate groups can hold the same object. No pending state lives here.
pub(crate) struct Sighand(IrqSpinLock<[SignalAction; 64]>);

impl Sighand {
    fn new(actions: [SignalAction; 64]) -> Arc<Self> {
        Arc::new(Self(IrqSpinLock::new_leveled(actions, 4, "Signal dispositions")))
    }

    pub(super) fn empty() -> Arc<Self> {
        Self::new([SignalAction::default(); 64])
    }

    pub(super) fn inherit(source: &Arc<Self>, share: bool, clear: bool) -> Arc<Self> {
        if share {
            debug_assert!(!clear);
            return source.clone();
        }
        let mut actions = *source.0.lock();
        if clear {
            Self::clear_caught(&mut actions);
        }
        Self::new(actions)
    }

    fn clear_caught(actions: &mut [SignalAction; 64]) {
        for action in actions {
            let handler = if action.handler == SIG_IGN { SIG_IGN } else { 0 };
            *action = SignalAction { handler, ..SignalAction::default() };
        }
    }

    /// Commit into an already allocated, unpublished table. The source is
    /// read under one lock; no peer is reset and no allocation is needed.
    pub(super) fn reset_from(&mut self, source: &Self) {
        let dest = self.0.get_mut();
        *dest = *source.0.lock();
        Self::clear_caught(dest);
    }

    pub(crate) fn action(&self, signo: usize) -> SignalAction {
        self.0.lock()[signo - 1]
    }

    pub(crate) fn replace(&self, signo: usize, action: SignalAction) -> SignalAction {
        core::mem::replace(&mut self.0.lock()[signo - 1], action)
    }

    pub(crate) fn force_default(&self, signo: usize, blocked: bool) -> bool {
        let mut actions = self.0.lock();
        let action = &mut actions[signo - 1];
        if blocked || action.handler == SIG_IGN {
            *action = SignalAction::default();
            return true;
        }
        false
    }

    pub(crate) fn take_for_delivery(&self, signo: usize) -> SignalAction {
        let mut actions = self.0.lock();
        let action = actions[signo - 1];
        // Selecting the handler and consuming a one-shot disposition must be
        // atomic even when the two receivers are in different thread groups.
        if action.handler > SIG_IGN && action.flags & SA_RESETHAND != 0 {
            actions[signo - 1].handler = 0;
        }
        action
    }

    /// The predicate only inspects the disposition; it must not acquire locks.
    pub(crate) fn first_matching(
        &self, mut ready: u64, matches: impl Fn(SignalAction, usize) -> bool,
    ) -> Option<usize> {
        if ready == 0 {
            return None;
        }
        let actions = self.0.lock();
        while ready != 0 {
            let index = ready.trailing_zeros() as usize;
            ready &= ready - 1;
            if matches(actions[index], index + 1) {
                return Some(index + 1);
            }
        }
        None
    }
}
