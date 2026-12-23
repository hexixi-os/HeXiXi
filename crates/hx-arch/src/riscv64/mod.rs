mod fdt;
mod plic;
mod sbi;
#[cfg(feature = "smp")]
mod smp;
mod trap_cx;
#[cfg(feature = "smp")]
mod user_access;

pub use sbi::{console_getchar, console_putchar, set_timer};
#[cfg(feature = "smp")]
pub use smp::{boot as boot_smp, mark_cpu_online, next_hart, online_hart_mask};
#[cfg(feature = "smp")]
pub(crate) use smp::flush_remote;
pub use trap_cx::TrapContext;

#[cfg(not(feature = "smp"))]
impl crate::traits::ArchUserAccess for CurrentArch {}

use crate::boot::BootInfo;
use crate::codec::{
    rv64_decode_mcontext, rv64_encode_mcontext, rv64_root_to_token, rv64_token_to_root,
    Rv64PteCodec, RV64_FRAME_SIZE, RV64_MINSIGSTKSZ, RV64_PA_BITS, RV64_SIGRETURN_TRAMPOLINE,
};
use crate::traits::{
    ArchCpu, ArchIrqController, ArchMmu, ArchSignalFrame, KernelRegion, KernelRegions,
    KernelSectionBounds, TrapCause, MAX_CPUS,
};
use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicUsize, Ordering};
use hx_abi::SysResult;
use hx_mm_types::{MapPerm, PhysAddr, PhysPageNum, VirtAddr};
use riscv::register::{
    mtvec::TrapMode,
    satp,
    scause::{self, Exception, Interrupt, Trap},
    sepc, sie, sstatus, stval, stvec, time,
};

#[cfg(not(feature = "smp"))]
global_asm!(include_str!("entry.S"));
#[cfg(feature = "smp")]
global_asm!(include_str!("smp_entry.S"), max_harts = const smp::MAX_HARTS);
global_asm!(include_str!("boot_vm.S"));
global_asm!(include_str!("trap.S"));
global_asm!(include_str!("switch.S"));

const DEFAULT_CLOCK_FREQ: usize = 12_500_000;
const KERNEL_OFFSET: usize = 0xffff_ffc0_0000_0000;
const VIRT_TEST_ADDR: usize = 0x10_0000;
const QEMU_EXIT_SUCCESS: u32 = 0x5555;
const QEMU_EXIT_FAILURE: u32 = (1 << 16) | 0x3333;
const VIRTIO_MMIO_BASE: usize = 0x1000_1000;
const VIRTIO_MMIO_SLOT_SIZE: usize = 0x1000;
const VIRTIO_MMIO_SLOTS: usize = 8;

const QEMU_MMIO: &[(&str, usize, usize)] = &[
    ("mmio-virt-test", 0x0010_0000, 0x00_2000),
    ("mmio-plic", plic::PLIC_BASE, plic::PLIC_SIZE),
    (
        "mmio-virtio",
        VIRTIO_MMIO_BASE,
        VIRTIO_MMIO_SLOT_SIZE * VIRTIO_MMIO_SLOTS,
    ),
];

const SMP_AD: bool = cfg!(feature = "smp");

/// RISC-V64 HAL marker type implementing all `hx-arch` traits.
pub type CurrentArch = Rv64PteCodec<SMP_AD>;

impl ArchCpu for CurrentArch {
    const NAME: &'static str = "riscv64";
    const ELF_MACHINE: u16 = 243;
    const MAX_CPUS: usize = MAX_CPUS;
    const OFFICIAL_BASIC_INTERPRETER: &'static str = "/lib/ld-linux-riscv64-lp64d.so.1";
    const CLONE_CHILD_TID_FIRST: bool = false;

    #[inline]
    fn cpu_id() -> usize {
        hart_id()
    }

    #[inline]
    fn irq_enabled() -> bool {
        sstatus::read().sie()
    }

    #[inline]
    fn irq_disable() -> bool {
        let old: usize;
        unsafe {
            asm!("csrrci {}, sstatus, 2", out(reg) old, options(nomem, nostack));
        }
        old & 2 != 0
    }

    #[inline]
    fn irq_restore(was_enabled: bool) {
        if was_enabled {
            unsafe {
                sstatus::set_sie();
            }
        }
    }

    #[inline]
    fn wait_for_interrupt() {
        unsafe {
            asm!("wfi", options(nomem, nostack));
        }
        #[cfg(feature = "smp")]
        handle_software_interrupt();
    }

    #[cfg(feature = "smp")]
    #[inline]
    fn send_ipi(cpu_mask: usize) {
        smp::send_ipi(cpu_mask);
    }

    #[cfg(feature = "smp")]
    fn boot_secondary_cpus(hart_mask: usize, kernel_token: usize, secondary_entry: fn(usize) -> !) {
        smp::boot(hart_mask, kernel_token, secondary_entry);
    }

    fn shutdown() -> ! {
        sbi::shutdown()
    }

    fn shutdown_with_status(success: bool) -> ! {
        let code = if success {
            QEMU_EXIT_SUCCESS
        } else {
            QEMU_EXIT_FAILURE
        };
        unsafe {
            asm!("sw {0}, 0({1})", in(reg) code, in(reg) mmio_address(VIRT_TEST_ADDR));
            loop {
                asm!("wfi", options(nomem, nostack));
            }
        }
    }
}

impl ArchMmu for CurrentArch {
    const PA_BITS: usize = RV64_PA_BITS;
    const RAM_BASE: usize = 0x8000_0000;
    const DEFAULT_MEMORY_END: usize = 0x8FF0_0000;
    const FLUSH_TLB_ON_DROP: bool = false;

    #[inline]
    fn phys_to_virt(pa: PhysAddr) -> VirtAddr {
        VirtAddr::new_raw(KERNEL_OFFSET + pa.0)
    }

    #[inline]
    fn kernel_virt_to_phys(va: usize) -> PhysAddr {
        PhysAddr(va.wrapping_sub(KERNEL_OFFSET))
    }

    #[inline]
    fn mmio_phys_to_virt(pa: PhysAddr, _size: usize) -> VirtAddr {
        VirtAddr::new_raw(mmio_address(pa.0))
    }

    #[inline]
    fn root_to_token(root_ppn: PhysPageNum) -> usize {
        rv64_root_to_token(root_ppn.0)
    }

    #[inline]
    fn token_to_root(token: usize) -> PhysPageNum {
        PhysPageNum(rv64_token_to_root(token))
    }

    #[inline]
    fn activate_table(root_ppn: PhysPageNum) {
        activate_token(Self::root_to_token(root_ppn));
    }

    #[inline]
    fn flush_tlb_local(va: Option<VirtAddr>) {
        #[cfg(feature = "smp")]
        unsafe {
            asm!("fence rw, rw");
        }
        match va {
            Some(addr) => unsafe {
                asm!("sfence.vma {va}, zero", va = in(reg) addr.as_raw());
            },
            None => unsafe {
                asm!("sfence.vma");
            },
        }
    }

    #[cfg(feature = "smp")]
    #[inline]
    fn flush_tlb_all(va: Option<VirtAddr>) {
        crate::flush_tlb_mask(smp::online_hart_mask() | (1 << hart_id()), va);
    }

    #[inline]
    fn fence_icache() {
        unsafe {
            asm!("fence.i");
        }
    }

    fn kernel_regions(ram_end: usize) -> KernelRegions {
        extern "C" {
            fn stext();
            fn etext();
            fn srodata();
            fn erodata();
            fn sdata();
            fn edata();
            fn sbss_with_stack();
            fn ebss();
            fn ekernel();
        }
        let mut regions = KernelRegions::empty();
        regions.push(KernelRegion {
            name: ".text",
            start: stext as usize,
            end: etext as usize,
            perm: MapPerm::R | MapPerm::X,
        });
        regions.push(KernelRegion {
            name: ".rodata",
            start: srodata as usize,
            end: erodata as usize,
            perm: MapPerm::R,
        });
        regions.push(KernelRegion {
            name: ".data",
            start: sdata as usize,
            end: edata as usize,
            perm: MapPerm::R | MapPerm::W,
        });
        regions.push(KernelRegion {
            name: ".bss",
            start: sbss_with_stack as usize,
            end: ebss as usize,
            perm: MapPerm::R | MapPerm::W,
        });
        regions.push(KernelRegion {
            name: "physical memory",
            start: ekernel as usize,
            end: Self::phys_to_virt(PhysAddr(ram_end)).as_raw(),
            perm: MapPerm::R | MapPerm::W,
        });
        for &(name, base, size) in QEMU_MMIO {
            regions.push(KernelRegion {
                name,
                start: mmio_address(base),
                end: mmio_address(base + size),
                perm: MapPerm::R | MapPerm::W,
            });
        }
        regions
    }

    fn kernel_section_bounds() -> Option<KernelSectionBounds> {
        extern "C" {
            fn stext();
            fn etext();
            fn srodata();
            fn erodata();
            fn sdata();
            fn edata();
        }
        Some(KernelSectionBounds {
            text: (stext as usize, etext as usize),
            rodata: (srodata as usize, erodata as usize),
            data: (sdata as usize, edata as usize),
        })
    }
}

impl ArchSignalFrame for CurrentArch {
    type Context = TrapContext;

    const MINSIGSTKSZ: usize = RV64_MINSIGSTKSZ;
    const FRAME_SIZE: usize = RV64_FRAME_SIZE;
    const SIGRETURN_TRAMPOLINE: &'static [u8] = &RV64_SIGRETURN_TRAMPOLINE;

    fn encode_mcontext(tf: &Self::Context, dst: &mut [u8]) {
        rv64_encode_mcontext(tf.sepc, &tf.x, &tf.f, tf.fcsr, dst);
    }

    fn decode_mcontext(src: &[u8], tf: &mut Self::Context) -> SysResult<()> {
        rv64_decode_mcontext(src, &mut tf.sepc, &mut tf.x, &mut tf.f, &mut tf.fcsr)
    }
}

/// RISC-V64 PLIC external interrupt controller implementation (PR-32).
impl ArchIrqController for CurrentArch {
    fn init_boot_cpu() {
        plic::init_cpu(hart_id());
    }

    fn init_secondary_cpu(cpu_id: usize) {
        plic::init_cpu(cpu_id);
    }

    fn enable_irq(irq: u32) {
        plic::enable_irq(irq);
    }

    fn disable_irq(irq: u32) {
        plic::disable_irq(irq);
    }

    fn claim_irq() -> Option<u32> {
        plic::claim_irq()
    }

    fn complete_irq(irq: u32) {
        plic::complete_irq(irq);
    }
}

#[inline]
fn hart_id() -> usize {
    #[cfg(feature = "smp")]
    {
        let hart: usize;
        unsafe {
            asm!("mv {}, tp", out(reg) hart, options(nomem, nostack));
        }
        hart
    }
    #[cfg(not(feature = "smp"))]
    {
        0
    }
}

pub fn boot_info() -> BootInfo {
    fdt::detect_boot_info()
}

pub const fn mmio_address(pa: usize) -> usize {
    KERNEL_OFFSET + pa
}

#[inline]
fn activate_token(token: usize) {
    if satp::read().bits() != token {
        satp::write(token);
        // User roots use ASID 0. Invalidate old translations when changing roots.
        CurrentArch::flush_tlb_local(None);
    }
}

#[inline(always)]
pub fn frame_pointer() -> usize {
    let fp: usize;
    unsafe {
        asm!("mv {}, s0", out(reg) fp);
    }
    fp
}

pub fn write_panic_message(w: &mut dyn core::fmt::Write, info: &core::panic::PanicInfo) {
    if let Some(message) = info.message() {
        let _ = write!(w, " msg={}", message);
    }
}

static TIMER_FREQ: AtomicUsize = AtomicUsize::new(DEFAULT_CLOCK_FREQ);

pub fn set_timer_frequency(freq: usize) {
    if freq >= 1_000 {
        TIMER_FREQ.store(freq, Ordering::Relaxed);
    }
}

pub fn read_ticks() -> usize {
    time::read()
}

pub fn timer_frequency() -> usize {
    TIMER_FREQ.load(Ordering::Relaxed)
}

pub fn enable_timer_interrupt() {
    unsafe {
        sie::set_stimer();
        #[cfg(feature = "smp")]
        sie::set_ssoft();
    }
}

fn user_status() -> usize {
    // Return to U mode with FP enabled.
    const SPP: usize = 1 << 8;
    const FS_DIRTY: usize = 3 << 13;
    (sstatus::read().bits() & !SPP) | FS_DIRTY
}

pub fn install_kernel_trap(handler: usize) {
    unsafe {
        stvec::write(handler, TrapMode::Direct);
    }
}

pub fn handle_software_interrupt() {
    unsafe {
        asm!("csrci sip, 2", options(nomem, nostack));
    }
}

pub fn trap_info() -> (TrapCause, usize, usize) {
    let raw = scause::read();
    let cause = match raw.cause() {
        Trap::Exception(Exception::UserEnvCall) => TrapCause::Syscall,
        Trap::Exception(Exception::StorePageFault) => TrapCause::StorePageFault,
        Trap::Exception(Exception::LoadPageFault) => TrapCause::LoadPageFault,
        Trap::Exception(Exception::InstructionPageFault) => TrapCause::InstructionPageFault,
        Trap::Exception(
            Exception::StoreFault | Exception::InstructionFault | Exception::LoadFault,
        ) => TrapCause::AccessFault,
        Trap::Exception(Exception::IllegalInstruction) => TrapCause::IllegalInstruction,
        Trap::Exception(Exception::Breakpoint) => TrapCause::Breakpoint,
        Trap::Interrupt(Interrupt::SupervisorTimer) => TrapCause::TimerInterrupt,
        Trap::Interrupt(Interrupt::SupervisorExternal) => TrapCause::ExternalInterrupt(0),
        Trap::Interrupt(Interrupt::SupervisorSoft) => TrapCause::SoftwareInterrupt,
        _ => TrapCause::Unknown(raw.bits()),
    };
    (cause, stval::read(), sepc::read())
}

pub unsafe fn return_to_user(
    context: *mut TrapContext,
    _context_va: usize,
    token: usize,
    before_return: fn(),
) -> ! {
    extern "C" {
        fn __alltraps();
        fn __restore();
    }
    (*context).kernel_hart = hart_id();
    activate_token(token);
    stvec::write(__alltraps as usize, TrapMode::Direct);
    before_return();
    asm!(
        "jr {restore_va}",
        restore_va = in(reg) __restore as usize,
        in("a0") context,
        options(noreturn)
    );
}
