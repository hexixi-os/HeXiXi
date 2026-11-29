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

#[cfg(all(feature = "smp", not(target_arch = "riscv64")))]
compile_error!("SMP is supported on RISC-V QEMU virt");

pub mod boot;
pub mod codec;
pub mod traits;

#[cfg(target_arch = "riscv64")]
pub mod riscv64;

#[cfg(target_arch = "loongarch64")]
pub mod loongarch64;

#[cfg(not(any(target_arch = "riscv64", target_arch = "loongarch64")))]
mod host;

#[cfg(target_arch = "riscv64")]
use riscv64 as imp;

#[cfg(target_arch = "loongarch64")]
use loongarch64 as imp;

#[cfg(not(any(target_arch = "riscv64", target_arch = "loongarch64")))]
use host as imp;

pub use boot::BootInfo;
pub use imp::{CurrentArch, TrapContext};
pub use traits::{
    ArchCpu, ArchIrqController, ArchMmu, ArchSignalFrame, ArchUserAccess, KernelRegion,
    KernelRegions, KernelSectionBounds, TrapCause, TrapFrameOps, MAX_CPUS, TRAMPOLINE,
};

pub const NAME: &str = CurrentArch::NAME;
pub const ELF_MACHINE: u16 = CurrentArch::ELF_MACHINE;
pub const OFFICIAL_BASIC_INTERPRETER: &str = CurrentArch::OFFICIAL_BASIC_INTERPRETER;
pub const CLONE_CHILD_TID_FIRST: bool = CurrentArch::CLONE_CHILD_TID_FIRST;
pub const RAM_BASE: usize = CurrentArch::RAM_BASE;
pub const PA_BITS: usize = CurrentArch::PA_BITS;
pub const DEFAULT_MEMORY_END: usize = CurrentArch::DEFAULT_MEMORY_END;
pub const MAX_HARTS: usize = CurrentArch::MAX_CPUS;
pub const SIGRETURN_CODE: &[u8] = CurrentArch::SIGRETURN_TRAMPOLINE;

#[inline]
pub fn cpu_id() -> usize {
    CurrentArch::cpu_id()
}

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
pub fn wait_for_interrupt() {
    CurrentArch::wait_for_interrupt()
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
pub fn boot_info() -> BootInfo {
    imp::boot_info()
}

#[inline]
pub fn console_putchar(ch: usize) {
    imp::console_putchar(ch)
}

#[inline]
pub fn console_getchar() -> usize {
    imp::console_getchar()
}

#[inline]
pub fn read_ticks() -> usize {
    imp::read_ticks()
}

#[inline]
pub fn timer_frequency() -> usize {
    imp::timer_frequency()
}

#[inline]
pub fn set_timer_frequency(freq: usize) {
    imp::set_timer_frequency(freq)
}

#[inline]
pub fn set_timer(deadline: usize) {
    imp::set_timer(deadline)
}

#[inline]
pub fn enable_timer_interrupt() {
    imp::enable_timer_interrupt()
}

#[inline]
pub fn frame_pointer() -> usize {
    imp::frame_pointer()
}

pub fn write_panic_message(w: &mut dyn core::fmt::Write, info: &core::panic::PanicInfo) {
    imp::write_panic_message(w, info)
}

#[inline]
pub fn install_kernel_trap(handler: usize) {
    imp::install_kernel_trap(handler)
}

#[inline]
pub fn trap_info() -> (TrapCause, usize, usize) {
    imp::trap_info()
}

#[inline]
pub unsafe fn return_to_user(
    context: *mut TrapContext,
    context_va: usize,
    token: usize,
    before_return: fn(),
) -> ! {
    imp::return_to_user(context, context_va, token, before_return)
}

#[inline]
pub fn phys_to_virt(pa: usize) -> usize {
    CurrentArch::phys_to_virt(hx_mm_types::PhysAddr(pa)).as_raw()
}

#[inline]
pub fn kernel_virt_to_phys(va: usize) -> hx_mm_types::PhysAddr {
    CurrentArch::kernel_virt_to_phys(va)
}

#[inline]
pub fn mmio_phys_to_virt(pa: usize, size: usize) -> usize {
    CurrentArch::mmio_phys_to_virt(hx_mm_types::PhysAddr(pa), size).as_raw()
}

#[inline]
pub fn mmio_address(pa: usize) -> usize {
    imp::mmio_address(pa)
}

#[inline]
pub fn root_to_token(ppn: usize) -> usize {
    CurrentArch::root_to_token(hx_mm_types::PhysPageNum(ppn))
}

#[inline]
pub fn token_to_root(token: usize) -> usize {
    CurrentArch::token_to_root(token).0
}

#[inline]
pub fn directory_entry(ppn: usize) -> usize {
    CurrentArch::encode_pte(hx_mm_types::PhysPageNum(ppn), hx_mm_types::PteFlags::V, false)
}

#[inline]
pub fn pte(ppn: usize, flags: u8) -> usize {
    CurrentArch::encode_pte(
        hx_mm_types::PhysPageNum(ppn),
        hx_mm_types::PteFlags::from_bits_truncate(flags),
        true,
    )
}

#[inline]
pub fn pte_ppn(raw: usize) -> usize {
    CurrentArch::decode_pte(raw).0 .0
}

#[inline]
pub fn pte_flags(raw: usize) -> u8 {
    CurrentArch::decode_pte(raw).1.bits()
}

#[inline]
pub fn activate_kernel_table(token: usize) {
    CurrentArch::activate_table(CurrentArch::token_to_root(token));
}

#[inline]
pub fn flush_tlb() {
    CurrentArch::flush_tlb_all(None);
}

#[inline]
pub fn local_flush_tlb() {
    CurrentArch::flush_tlb_local(None);
}

#[inline]
pub fn local_flush_tlb_page(va: usize) {
    CurrentArch::flush_tlb_local(Some(hx_mm_types::VirtAddr::new_raw(va)));
}

#[inline]
pub fn fence_icache() {
    CurrentArch::fence_icache();
}

#[inline]
pub fn boot_smp(configured: usize, kernel_token: usize, secondary_entry: fn(usize) -> !) {
    CurrentArch::boot_secondary_cpus(configured, kernel_token, secondary_entry);
}

#[inline]
pub fn mark_cpu_online(cpu: usize) {
    imp::mark_cpu_online(cpu);
}

#[inline]
pub fn online_hart_mask() -> usize {
    imp::online_hart_mask()
}

#[inline]
pub fn next_hart() -> usize {
    imp::next_hart()
}
