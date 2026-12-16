//! HeXiXi Layer 1 synchronization primitives, cacheline-padded `PerCpu<T>`,
//! and callback-driven `WaitQueue` / `Pollable` event substrate.
//!
//! Architectural guarantees (see `docs/ARCHITECTURE.md` §3.2 & §4):
//! - Zero reverse Cargo dependency on upper kernel layers; CPU IRQ control and
//!   task sleep/wake hooks are injected via static thin-pointer vtables (`hooks`).
//! - Zero architecture-conditional compilation directives (all CPU hooks injected).
//! - Per-CPU IRQ nesting depth tracking ensures nested `IrqSpinLock` / `RwSpinLock`
//!   guards never prematurely re-enable local interrupts, even under out-of-order drops.
//! - Directly testable on the host via `cargo test -p hx-sync`.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod hooks;
mod irq;
#[cfg(feature = "lockdep")]
pub mod lockdep;
mod percpu;
mod rwlock;
mod sleep_mutex;
mod spin;
mod wait_queue;

pub use hooks::{register_arch_hooks, register_task_hooks, ArchHooks, TaskHooks};
pub use irq::{current_irq_depth, IrqGuard};
pub use percpu::{CachePadded, PerCpu, MAX_CPUS};
pub use rwlock::{RwSpinLock, RwSpinReadGuard, RwSpinWriteGuard};
pub use sleep_mutex::{SleepMutex, SleepMutexGuard};
pub use spin::{IrqSpinGuard, IrqSpinLock};
pub use wait_queue::{PollEvents, Pollable, WaitQueue, WaitToken, WakeCallback};
