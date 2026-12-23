//! HeXiXi Layer 1 dual-architecture HAL (`riscv64` and `loongarch64`).
//!
//! Architectural guarantees (see `docs/ARCHITECTURE.md` §2.2 & §3.3):
//! - Concentrates low-level hardware `unsafe`, inline assembly, CSR access,
//!   PTE bit layout, trap frame layout, signal mcontext layout, and user-memory
//!   atomic access into one Layer 1 crate.
//! - Depends only on Layer 0 crates (`hx-abi`, `hx-mm-types`) plus target CSR crate
//!   `riscv` on `riscv64`. Zero reverse dependencies on `os` or `hx-sync`.

#![cfg_attr(not(test), no_std)]
#![cfg_attr(all(target_arch = "riscv64", feature = "smp"), feature(asm_const))]
#![cfg_attr(target_arch = "riscv64", feature(panic_info_message))]

pub mod boot;
pub mod codec;
pub mod traits;

pub use boot::BootInfo;
pub use traits::{
    ArchCpu, ArchIrqController, ArchMmu, ArchSignalFrame, ArchUserAccess, KernelRegion,
    KernelRegions, KernelSectionBounds, TrapCause, TrapFrameOps, MAX_CPUS, TRAMPOLINE,
};

#[cfg(target_arch = "riscv64")]
mod riscv64;

#[cfg(target_arch = "loongarch64")]
mod loongarch64;

#[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
pub use target::*;

#[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
mod target {
    use super::{ArchCpu, ArchIrqController, ArchMmu, ArchSignalFrame};
    use hx_mm_types::{PhysAddr, VirtAddr};

    #[cfg(target_arch = "loongarch64")]
    use super::loongarch64 as imp;
    #[cfg(target_arch = "riscv64")]
    use super::riscv64 as imp;

    pub use imp::{
        boot_info, console_getchar, console_putchar, enable_timer_interrupt, frame_pointer,
        handle_software_interrupt, install_kernel_trap, mmio_address, read_ticks, return_to_user,
        set_timer, set_timer_frequency, timer_frequency, trap_info, write_panic_message,
        CurrentArch, TrapContext,
    };

    #[cfg(feature = "smp")]
    pub use imp::{boot_smp, mark_cpu_online, next_hart, online_hart_mask};

    #[cfg(not(feature = "smp"))]
    pub const fn online_hart_mask() -> usize {
        1
    }

    pub const NAME: &str = CurrentArch::NAME;
    pub const ELF_MACHINE: u16 = CurrentArch::ELF_MACHINE;
    pub const OFFICIAL_BASIC_INTERPRETER: &str = CurrentArch::OFFICIAL_BASIC_INTERPRETER;
    pub const CLONE_CHILD_TID_FIRST: bool = CurrentArch::CLONE_CHILD_TID_FIRST;
    pub const RAM_BASE: usize = CurrentArch::RAM_BASE;
    pub const DEFAULT_MEMORY_END: usize = CurrentArch::DEFAULT_MEMORY_END;
    pub const MAX_HARTS: usize = CurrentArch::MAX_CPUS;
    pub const SIGRETURN_CODE: &[u8] = CurrentArch::SIGRETURN_TRAMPOLINE;

    #[inline]
    pub fn hart_id() -> usize {
        CurrentArch::cpu_id()
    }

    #[inline]
    pub fn irq_enabled() -> bool {
        CurrentArch::irq_enabled()
    }

    #[inline]
    pub fn irq_disable() -> bool {
        CurrentArch::irq_disable()
    }

    #[inline]
    pub fn irq_restore(was_enabled: bool) {
        CurrentArch::irq_restore(was_enabled)
    }

    #[inline]
    pub fn on_user_trap() {
        CurrentArch::on_user_trap();
    }

    #[inline]
    pub fn shutdown() -> ! {
        CurrentArch::shutdown()
    }

    #[inline]
    pub fn shutdown_with_status(success: bool) -> ! {
        CurrentArch::shutdown_with_status(success)
    }

    #[inline]
    pub fn phys_to_virt(pa: usize) -> usize {
        CurrentArch::phys_to_virt(PhysAddr(pa)).as_raw()
    }

    #[inline]
    pub fn kernel_virt_to_phys(va: usize) -> PhysAddr {
        CurrentArch::kernel_virt_to_phys(va)
    }

    #[inline]
    pub fn mmio_phys_to_virt(pa: usize, size: usize) -> usize {
        CurrentArch::mmio_phys_to_virt(PhysAddr(pa), size).as_raw()
    }

    #[inline]
    pub fn activate_kernel_table(token: usize) {
        CurrentArch::activate_table(CurrentArch::token_to_root(token));
    }

    #[inline]
    pub fn flush_tlb() {
        CurrentArch::flush_tlb_all(None);
    }

    /// Invalidate translations on the selected CPUs. `None` invalidates the whole TLB.
    #[inline]
    pub fn flush_tlb_mask(cpu_mask: usize, va: Option<VirtAddr>) {
        let local = 1 << hart_id();
        if cpu_mask & local != 0 {
            CurrentArch::flush_tlb_local(va);
        }
        #[cfg(feature = "smp")]
        if cpu_mask & !local != 0 {
            imp::flush_remote(cpu_mask & !local, va);
        }
    }

    #[inline]
    pub fn local_flush_tlb() {
        CurrentArch::flush_tlb_local(None);
    }

    #[inline]
    pub fn local_flush_tlb_page(va: usize) {
        CurrentArch::flush_tlb_local(Some(VirtAddr::new_raw(va)));
    }

    #[inline]
    pub fn fence_icache() {
        CurrentArch::fence_icache();
    }

    #[inline]
    pub fn wait_for_interrupt() {
        CurrentArch::wait_for_interrupt();
    }

    #[cfg(feature = "smp")]
    #[inline]
    pub fn send_ipi(cpu_mask: usize) {
        CurrentArch::send_ipi(cpu_mask);
    }

    #[inline]
    pub fn init_irq_boot_cpu() {
        CurrentArch::init_boot_cpu();
    }

    #[inline]
    pub fn init_irq_secondary_cpu(cpu_id: usize) {
        CurrentArch::init_secondary_cpu(cpu_id);
    }

    #[inline]
    pub fn enable_irq(irq: u32) {
        CurrentArch::enable_irq(irq);
    }

    #[inline]
    pub fn disable_irq(irq: u32) {
        CurrentArch::disable_irq(irq);
    }

    #[inline]
    pub fn claim_irq() -> Option<u32> {
        CurrentArch::claim_irq()
    }

    #[inline]
    pub fn complete_irq(irq: u32) {
        CurrentArch::complete_irq(irq);
    }
}
