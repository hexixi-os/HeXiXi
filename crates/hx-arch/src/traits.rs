//! Unified dual-architecture HAL traits (`docs/ARCHITECTURE.md` §3.3).

use hx_abi::SysResult;
use hx_mm_types::{MapPerm, PhysAddr, PhysPageNum, PteFlags, VirtAddr, PAGE_SIZE};

/// Maximum logical CPUs supported by the architecture HAL.
pub const MAX_CPUS: usize = 8;

/// Highest virtual page reserved for the trap trampoline (RV64) and kernel stack anchor.
pub const TRAMPOLINE: usize = usize::MAX - PAGE_SIZE + 1;

/// Architecture-independent trap classification.
///
/// Replaces target-specific `#[cfg(target_arch)]` variants in upper layers and
/// reserves `ExternalInterrupt` / `SoftwareInterrupt` for PR-32/33.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrapCause {
    Syscall,
    LoadPageFault,
    StorePageFault,
    InstructionPageFault,
    AccessFault,
    IllegalInstruction,
    Breakpoint,
    FloatingPoint,
    TimerInterrupt,
    ExternalInterrupt(u32),
    SoftwareInterrupt,
    Unknown(usize),
}

/// Static kernel address-space mapping region yielded during early MMU bring-up.
#[derive(Debug, Clone, Copy)]
pub struct KernelRegion {
    pub name: &'static str,
    pub start: usize,
    pub end: usize,
    pub perm: MapPerm,
}

/// Stack-allocated list of identity-mapped kernel regions (usable before heap init).
pub struct KernelRegions {
    entries: [Option<KernelRegion>; 16],
    len: usize,
}

impl KernelRegions {
    pub const fn empty() -> Self {
        Self {
            entries: [None; 16],
            len: 0,
        }
    }

    pub fn push(&mut self, region: KernelRegion) {
        assert!(self.len < self.entries.len(), "too many kernel regions");
        self.entries[self.len] = Some(region);
        self.len += 1;
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = &KernelRegion> {
        self.entries[..self.len].iter().filter_map(|r| r.as_ref())
    }
}

/// Kernel linker section boundaries used by `remap_test` when identity-mapped.
#[derive(Debug, Clone, Copy)]
pub struct KernelSectionBounds {
    pub text: (usize, usize),
    pub rodata: (usize, usize),
    pub data: (usize, usize),
}

/// Architecture-independent accessor over a saved user trap frame.
pub trait TrapFrameOps: Sized {
    fn pc(&self) -> usize;
    fn set_pc(&mut self, pc: usize);
    fn sp(&self) -> usize;
    fn set_sp(&mut self, sp: usize);
    fn ra(&self) -> usize;
    fn set_ra(&mut self, ra: usize);
    fn fp(&self) -> usize;
    fn tls(&self) -> usize;
    fn set_tls(&mut self, tp: usize);
    fn syscall_id(&self) -> usize;
    fn syscall_args(&self) -> [usize; 6];
    fn set_syscall_args(&mut self, args: &[usize; 6]);
    fn set_return_value(&mut self, ret: usize);
    fn set_arg(&mut self, index: usize, value: usize);
    fn set_kernel_sp(&mut self, kernel_sp: usize);
    fn new_user(
        entry: usize,
        sp: usize,
        kernel_token: usize,
        kernel_sp: usize,
        trap_entry: usize,
    ) -> Self;
}

/// Linux LP64 signal frame `mcontext` codec per architecture.
pub trait ArchSignalFrame {
    type Context: TrapFrameOps;

    const MINSIGSTKSZ: usize;
    const FRAME_SIZE: usize;
    const SIGRETURN_TRAMPOLINE: &'static [u8];

    fn encode_mcontext(tf: &Self::Context, dst: &mut [u8]);
    fn decode_mcontext(src: &[u8], tf: &mut Self::Context) -> SysResult<()>;
}

/// CPU identification, local IRQ masking, power-saving wait, SMP, and shutdown.
pub trait ArchCpu {
    const NAME: &'static str;
    const ELF_MACHINE: u16;
    const MAX_CPUS: usize;
    const OFFICIAL_BASIC_INTERPRETER: &'static str;
    const CLONE_CHILD_TID_FIRST: bool;

    fn cpu_id() -> usize;
    fn irq_enabled() -> bool;
    fn irq_disable() -> bool;
    fn irq_restore(was_enabled: bool);
    fn wait_for_interrupt();
    fn send_ipi(cpu_mask: usize);
    fn boot_secondary_cpus(
        hart_mask: usize,
        kernel_token: usize,
        secondary_entry: fn(usize) -> !,
    );
    fn shutdown() -> !;
    fn shutdown_with_status(success: bool) -> !;
}

/// MMU address translation, PTE encoding, TLB invalidation, and kernel map layout.
pub trait ArchMmu {
    const PA_BITS: usize;
    const PAGE_LEVELS: usize;
    const RAM_BASE: usize;
    const DEFAULT_MEMORY_END: usize;
    const NEEDS_TRAMPOLINE: bool;
    const FLUSH_TLB_ON_DROP: bool;

    fn phys_to_virt(pa: PhysAddr) -> VirtAddr;
    fn kernel_virt_to_phys(va: usize) -> PhysAddr;
    fn mmio_phys_to_virt(pa: PhysAddr, size: usize) -> VirtAddr;
    fn encode_pte(ppn: PhysPageNum, flags: PteFlags, is_leaf: bool) -> usize;
    fn decode_pte(raw: usize) -> (PhysPageNum, PteFlags);
    fn root_to_token(root_ppn: PhysPageNum) -> usize;
    fn token_to_root(token: usize) -> PhysPageNum;
    fn activate_table(root_ppn: PhysPageNum);
    fn flush_tlb_local(va: Option<VirtAddr>);
    fn flush_tlb_all(va: Option<VirtAddr>);
    fn fence_icache();
    fn trampoline_paddr() -> Option<PhysAddr>;
    fn kernel_regions(ram_end: usize) -> KernelRegions;
    fn kernel_section_bounds() -> Option<KernelSectionBounds>;
}

/// Low-level access to physical memory pages that may concurrently be mutated by
/// userspace running on another CPU hart.
pub trait ArchUserAccess {
    unsafe fn copy_from_user_raw(src_phys: *const u8, dst: *mut u8, len: usize);
    unsafe fn copy_to_user_raw(src: *const u8, dst_phys: *mut u8, len: usize);
    unsafe fn copy_live_bytes(src: *const u8, dst: *mut u8, len: usize);
    unsafe fn zero_user_raw(dst_phys: *mut u8, len: usize);

    unsafe fn load_user_u8(src_phys: *const u8) -> u8;
    unsafe fn store_user_u8(dst_phys: *mut u8, val: u8);
    unsafe fn load_user_u16(src_phys: *const u16) -> u16;
    unsafe fn store_user_u16(dst_phys: *mut u16, val: u16);
    unsafe fn load_user_u32(src_phys: *const u32) -> u32;
    unsafe fn store_user_u32(dst_phys: *mut u32, val: u32);
    unsafe fn load_user_i32(src_phys: *const i32) -> i32;
    unsafe fn store_user_i32(dst_phys: *mut i32, val: i32);
    unsafe fn load_user_u64(src_phys: *const u64) -> u64;
    unsafe fn store_user_u64(dst_phys: *mut u64, val: u64);
    unsafe fn load_user_i64(src_phys: *const i64) -> i64;
    unsafe fn store_user_i64(dst_phys: *mut i64, val: i64);
    unsafe fn load_user_usize(src_phys: *const usize) -> usize;
    unsafe fn store_user_usize(dst_phys: *mut usize, val: usize);
}

/// External interrupt controller contract (PLIC on RV64, EIOINTC+PCH-PIC on LA64).
///
/// Stubbed in PR-28 and wired to live device IRQs in PR-32.
pub trait ArchIrqController {
    fn init_boot_cpu();
    fn init_secondary_cpu(cpu_id: usize);
    fn enable_irq(irq: u32);
    fn disable_irq(irq: u32);
    fn claim_irq() -> Option<u32>;
    fn complete_irq(irq: u32);
}
