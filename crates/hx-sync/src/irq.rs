use core::marker::PhantomData;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::hooks;
use crate::{per_cpu_const, PerCpu};

struct CpuIrqState {
    depth: AtomicUsize,
    saved_enabled: AtomicBool,
}

impl CpuIrqState {
    const fn new() -> Self {
        Self {
            depth: AtomicUsize::new(0),
            saved_enabled: AtomicBool::new(false),
        }
    }
}

static CPU_IRQ_STATE: PerCpu<CpuIrqState> = per_cpu_const!(CpuIrqState::new());

/// RAII guard that masks local CPU interrupts and tracks per-CPU nesting depth.
///
/// Even if nested `IrqGuard`s are dropped out of order (e.g. hand-over-hand lock
/// coupling), local interrupts remain disabled until the per-CPU nesting depth
/// returns to `0`, at which point the initial interrupt state is restored.
#[derive(Debug)]
pub struct IrqGuard {
    cpu_id: usize,
    _not_send: PhantomData<*mut ()>,
}

impl IrqGuard {
    #[inline]
    pub fn new() -> Self {
        // Mask local interrupts BEFORE reading cpu_id so preemption cannot migrate us.
        let was_enabled = hooks::irq_disable();
        let cpu_id = hooks::cpu_id();
        let state = CPU_IRQ_STATE.get(cpu_id);
        let prev_depth = state.depth.fetch_add(1, Ordering::Acquire);
        if prev_depth == 0 {
            state.saved_enabled.store(was_enabled, Ordering::Relaxed);
        }
        Self {
            cpu_id,
            _not_send: PhantomData,
        }
    }

    #[inline]
    pub fn cpu_id(&self) -> usize {
        self.cpu_id
    }
}

impl Default for IrqGuard {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for IrqGuard {
    #[inline]
    fn drop(&mut self) {
        let state = CPU_IRQ_STATE.get(self.cpu_id);
        let prev_depth = state.depth.fetch_sub(1, Ordering::Release);
        debug_assert!(prev_depth > 0, "IrqGuard nesting depth underflow");
        if prev_depth == 1 {
            let was_enabled = state.saved_enabled.load(Ordering::Relaxed);
            hooks::irq_restore(was_enabled);
        }
    }
}

/// Returns the current CPU's `IrqGuard` / spinlock nesting depth.
///
/// Used by debug assertions in sleeping primitives (`SleepMutex`, `WaitQueue::wait_until`)
/// to enforce `ARCHITECTURE.md` §4 Redline 1 ("never sleep while holding a spinlock").
#[inline]
pub fn current_irq_depth() -> usize {
    CPU_IRQ_STATE
        .get(hooks::cpu_id())
        .depth
        .load(Ordering::Acquire)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::test_mock::{
        mock_irq_enabled, mock_irq_stats, reset_mock_irq_stats, set_mock_cpu_id,
    };

    #[test]
    fn nested_irq_guards_preserve_lifo_and_out_of_order_drops() {
        let _machine = crate::hooks::test_mock::acquire_mock_machine();
        set_mock_cpu_id(1);
        reset_mock_irq_stats(true);
        assert!(mock_irq_enabled());
        assert_eq!(current_irq_depth(), 0);

        // LIFO nesting: outer -> inner -> drop(inner) -> drop(outer)
        let g1 = IrqGuard::new();
        assert!(!mock_irq_enabled());
        assert_eq!(current_irq_depth(), 1);

        let g2 = IrqGuard::new();
        assert!(!mock_irq_enabled());
        assert_eq!(current_irq_depth(), 2);

        drop(g2);
        assert!(!mock_irq_enabled(), "inner drop must not re-enable IRQs");
        assert_eq!(current_irq_depth(), 1);

        drop(g1);
        assert!(mock_irq_enabled(), "outer drop must restore IRQs");
        assert_eq!(current_irq_depth(), 0);
        let (_, restores) = mock_irq_stats();
        assert_eq!(restores, 1);

        // Out-of-order (hand-over-hand) drop: g_a -> g_b -> drop(g_a) -> drop(g_b)
        reset_mock_irq_stats(true);
        let g_a = IrqGuard::new();
        let g_b = IrqGuard::new();
        drop(g_a);
        assert!(
            !mock_irq_enabled(),
            "out-of-order drop of outer guard must keep IRQs masked while g_b is held"
        );
        assert_eq!(current_irq_depth(), 1);
        drop(g_b);
        assert!(mock_irq_enabled());
        assert_eq!(current_irq_depth(), 0);

        // Initially disabled IRQs stay disabled when all guards drop
        reset_mock_irq_stats(false);
        {
            let _g1 = IrqGuard::new();
            let _g2 = IrqGuard::new();
            assert!(!mock_irq_enabled());
        }
        assert!(
            !mock_irq_enabled(),
            "IRQs that were already disabled must remain disabled"
        );
        let (_, restores_when_disabled) = mock_irq_stats();
        assert_eq!(restores_when_disabled, 0);
    }
}
