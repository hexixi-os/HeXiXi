//! Platform-agnostic external IRQ router (`docs/ARCHITECTURE.md` §3.4).
//!
//! Handlers run in interrupt context and must obey Architecture Redline 4
//! (Level 5~7 `IrqSpinLock` only, non-blocking, no large heap allocations).

use crate::arch;
use crate::sync::IrqSpinLock;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use hx_driver_core::IrqHandler;
use lazy_static::lazy_static;

lazy_static! {
    static ref IRQ_TABLE: IrqSpinLock<BTreeMap<u32, Arc<dyn IrqHandler>>> =
        IrqSpinLock::new_leveled(BTreeMap::new(), 6, "IRQ handler table");
}

pub fn init_irq_boot_cpu() {
    arch::init_irq_boot_cpu();
}

#[cfg(feature = "smp")]
pub fn init_irq_secondary_cpu(cpu_id: usize) {
    arch::init_irq_secondary_cpu(cpu_id);
}

pub fn register_irq(irq: u32, handler: Arc<dyn IrqHandler>) {
    IRQ_TABLE.lock().insert(irq, handler);
    arch::enable_irq(irq);
}

pub fn dispatch_external_irqs() {
    #[cfg(feature = "lockdep")]
    let _irq = hx_sync::lockdep::enter_interrupt();
    // Bounded drain loop to prevent livelock under interrupt storms.
    for _ in 0..32 {
        let Some(irq) = arch::claim_irq() else {
            break;
        };
        let handler = IRQ_TABLE.lock().get(&irq).cloned();
        if let Some(handler) = handler {
            handler.handle_irq(irq);
        }
        arch::complete_irq(irq);
    }
}
