//! Unified dual-architecture HAL traits (`docs/ARCHITECTURE.md` §3.3).

use hx_abi::SysResult;
use hx_mm_types::{MapPerm, PhysAddr, PhysPageNum, PteCodec, VirtAddr, PAGE_SIZE};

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
    /// Enable a lazy extension for this frame before retrying a trapped instruction.
    fn retry_disabled_extension(&mut self) -> bool { false }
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

#[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
macro_rules! impl_trap_frame_ops {
    (sp: $sp:literal, ra: $ra:literal, tp: $tp:literal, fp: $fp:literal,
     a0: $a0:literal, syscall: $syscall:literal) => {
        #[inline]
        fn pc(&self) -> usize {
            self.sepc
        }

        #[inline]
        fn set_pc(&mut self, pc: usize) {
            self.sepc = pc;
        }

        #[inline]
        fn sp(&self) -> usize {
            self.x[$sp]
        }

        #[inline]
        fn set_sp(&mut self, sp: usize) {
            self.x[$sp] = sp;
        }

        #[inline]
        fn ra(&self) -> usize {
            self.x[$ra]
        }

        #[inline]
        fn set_ra(&mut self, ra: usize) {
            self.x[$ra] = ra;
        }

        #[inline]
        fn fp(&self) -> usize {
            self.x[$fp]
        }

        #[inline]
        fn tls(&self) -> usize {
            self.x[$tp]
        }

        #[inline]
        fn set_tls(&mut self, tp: usize) {
            self.x[$tp] = tp;
        }

        #[inline]
        fn syscall_id(&self) -> usize {
            self.x[$syscall]
        }

        #[inline]
        fn syscall_args(&self) -> [usize; 6] {
            [
                self.x[$a0],
                self.x[$a0 + 1],
                self.x[$a0 + 2],
                self.x[$a0 + 3],
                self.x[$a0 + 4],
                self.x[$a0 + 5],
            ]
        }

        #[inline]
        fn set_syscall_args(&mut self, args: &[usize; 6]) {
            self.x[$a0..$a0 + 6].copy_from_slice(args);
        }

        #[inline]
        fn set_return_value(&mut self, ret: usize) {
            self.x[$a0] = ret;
        }

        #[inline]
        fn set_arg(&mut self, index: usize, value: usize) {
            debug_assert!(index < 6);
            self.x[$a0 + index] = value;
        }

        #[inline]
        fn set_kernel_sp(&mut self, kernel_sp: usize) {
            self.kernel_sp = kernel_sp;
        }
    };
}

#[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
pub(crate) use impl_trap_frame_ops;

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
    fn on_user_trap() {}
    fn send_ipi(_cpu_mask: usize) {}
    fn boot_secondary_cpus(
        _hart_mask: usize,
        _kernel_token: usize,
        _secondary_entry: fn(usize) -> !,
    ) {
    }
    fn shutdown() -> !;
    fn shutdown_with_status(success: bool) -> !;
}

/// MMU address translation, PTE encoding, TLB invalidation, and kernel map layout.
pub trait ArchMmu: PteCodec {
    const PA_BITS: usize;
    const RAM_BASE: usize;
    const DEFAULT_MEMORY_END: usize;
    const FLUSH_TLB_ON_DROP: bool;

    fn phys_to_virt(pa: PhysAddr) -> VirtAddr;
    fn kernel_virt_to_phys(va: usize) -> PhysAddr {
        PhysAddr::from_masked(va, Self::PA_BITS)
    }
    fn mmio_phys_to_virt(pa: PhysAddr, size: usize) -> VirtAddr;
    fn root_to_token(root_ppn: PhysPageNum) -> usize;
    fn token_to_root(token: usize) -> PhysPageNum;
    fn activate_table(root_ppn: PhysPageNum);
    fn flush_tlb_local(va: Option<VirtAddr>);
    fn flush_tlb_all(va: Option<VirtAddr>) {
        Self::flush_tlb_local(va);
    }
    fn fence_icache();
    fn trampoline_paddr() -> Option<PhysAddr> {
        None
    }
    fn kernel_regions(_ram_end: usize) -> KernelRegions {
        KernelRegions::empty()
    }
    fn kernel_section_bounds() -> Option<KernelSectionBounds> {
        None
    }
}

macro_rules! user_scalar_access {
    ($load:ident, $store:ident, $ty:ty) => {
        #[inline]
        unsafe fn $load(src_phys: *const $ty) -> $ty {
            src_phys.read()
        }

        #[inline]
        unsafe fn $store(dst_phys: *mut $ty, val: $ty) {
            dst_phys.write(val);
        }
    };
}

/// Low-level direct-map access to live user memory.
///
/// The defaults are for single-core targets. Targets permitting simultaneous
/// userspace access on other CPUs must provide their own implementations.
pub trait ArchUserAccess {
    #[inline]
    unsafe fn copy_live_bytes(src: *const u8, dst: *mut u8, len: usize) {
        core::ptr::copy(src, dst, len);
    }

    #[inline]
    unsafe fn zero_user_raw(dst_phys: *mut u8, len: usize) {
        dst_phys.write_bytes(0, len);
    }

    user_scalar_access!(load_user_u8, store_user_u8, u8);
    user_scalar_access!(load_user_u16, store_user_u16, u16);
    user_scalar_access!(load_user_u32, store_user_u32, u32);
    user_scalar_access!(load_user_i32, store_user_i32, i32);
    user_scalar_access!(load_user_u64, store_user_u64, u64);
    user_scalar_access!(load_user_i64, store_user_i64, i64);
    user_scalar_access!(load_user_usize, store_user_usize, usize);
}

/// External interrupt controller contract (PLIC on RV64, EIOINTC+PCH-PIC on LA64).
///
/// Stubbed in PR-28 and wired to live device IRQs in PR-32.
pub trait ArchIrqController {
    fn init_boot_cpu() {}
    fn init_secondary_cpu(_cpu_id: usize) {}
    fn enable_irq(_irq: u32) {}
    fn disable_irq(_irq: u32) {}
    fn claim_irq() -> Option<u32> {
        None
    }
    fn complete_irq(_irq: u32) {}
}
