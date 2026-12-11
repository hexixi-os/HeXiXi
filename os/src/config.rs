use core::sync::atomic::{AtomicBool, Ordering};

pub const USER_STACK_SIZE: usize = 4096 * 256;
// Exec path walks can hold VFS, EXT4, and VirtIO frames together on both architectures.
pub const KERNEL_STACK_SIZE: usize = 4096 * 4;
pub const MEMORY_END: usize = crate::arch::DEFAULT_MEMORY_END;
pub use hx_mm_types::PAGE_SIZE;

pub use crate::arch::TRAMPOLINE;
#[cfg(not(target_arch = "riscv64"))]
pub const TRAP_CONTEXT_BASE: usize = TRAMPOLINE - PAGE_SIZE;

static LEGACY_OSCOMP_IMAGE: AtomicBool = AtomicBool::new(false);

pub(crate) fn configure_legacy_oscomp_image(enabled: bool) {
    LEGACY_OSCOMP_IMAGE.store(enabled, Ordering::Relaxed);
}

pub(crate) fn legacy_oscomp_image() -> bool {
    LEGACY_OSCOMP_IMAGE.load(Ordering::Relaxed)
}
