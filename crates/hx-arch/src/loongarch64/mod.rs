mod boot;
mod irq;
#[cfg(feature = "smp")]
mod smp;
mod trap_cx;

pub use boot::boot_info;
#[cfg(feature = "smp")]
pub use smp::{boot as boot_smp, mark_cpu_online, next_hart, online_hart_mask};
#[cfg(feature = "smp")]
pub(crate) use smp::flush_remote;
pub use trap_cx::TrapContext;

#[cfg(not(feature = "smp"))]
#[no_mangle]
extern "C" fn rust_la_secondary() -> ! {
    loop {
        unsafe {
            asm!("idle 0");
        }
    }
}

#[inline]
pub(super) fn cpu_id() -> usize {
    let id: usize;
    unsafe {
        asm!("csrrd {}, 0x20", out(reg) id, options(nomem, nostack));
    }
    id & 0x1ff
}

use crate::codec::{
    la64_decode_mcontext, la64_encode_mcontext, la64_root_to_token, la64_token_to_root,
    La64PteCodec, LA64_FRAME_SIZE, LA64_MINSIGSTKSZ, LA64_PA_BITS, LA64_PA_MASK,
    LA64_SIGRETURN_TRAMPOLINE,
};
use crate::traits::{
    ArchCpu, ArchIrqController, ArchMmu, ArchSignalFrame, ArchUserAccess, TrapCause, MAX_CPUS,
};
use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicUsize, Ordering};
use hx_abi::SysResult;
use hx_mm_types::{PhysAddr, PhysPageNum, VirtAddr};

global_asm!(include_str!("entry.S"));
global_asm!(include_str!("trap.S"));
global_asm!(include_str!("switch.S"));

const DMW_CACHED: usize = 0x9000_0000_0000_0000;
const DMW_UNCACHED: usize = 0x8000_0000_0000_0000;
const UART: usize = 0x1fe0_01e0;
const PCI_MMIO_START: usize = 0x4000_0000;
const PCI_MMIO_END: usize = 0x8000_0000;

/// LoongArch64 HAL marker type implementing all `hx-arch` traits.
pub type CurrentArch = La64PteCodec;

impl ArchCpu for CurrentArch {
    const NAME: &'static str = "loongarch64";
    const ELF_MACHINE: u16 = 258;
    const MAX_CPUS: usize = MAX_CPUS;
    const OFFICIAL_BASIC_INTERPRETER: &'static str = "/lib64/ld-linux-loongarch-lp64d.so.1";
    const CLONE_CHILD_TID_FIRST: bool = true;

    #[inline]
    fn cpu_id() -> usize {
        cpu_id()
    }

    #[inline]
    fn irq_enabled() -> bool {
        let crmd: usize;
        unsafe {
            asm!("csrrd {}, 0x0", out(reg) crmd, options(nomem, nostack));
        }
        crmd & (1 << 2) != 0
    }

    #[inline]
    fn irq_disable() -> bool {
        let old: usize;
        unsafe {
            asm!(
                "csrxchg $t0, $t1, 0x0",
                inout("$t0") 0usize => old,
                in("$t1") 1usize << 2,
                options(nomem, nostack),
            );
        }
        old & (1 << 2) != 0
    }

    #[inline]
    fn irq_restore(was_enabled: bool) {
        if was_enabled {
            unsafe {
                asm!(
                    "csrxchg $t0, $t1, 0x0",
                    inout("$t0") 1usize << 2 => _,
                    in("$t1") 1usize << 2,
                    options(nomem, nostack),
                );
            }
        }
    }

    #[inline]
    fn wait_for_interrupt() {
        unsafe {
            asm!("idle 0", options(nomem, nostack));
        }
        #[cfg(feature = "smp")]
        smp::clear_local_ipi();
    }

    #[cfg(feature = "smp")]
    #[inline]
    fn on_user_trap() {
        smp::enter_kernel();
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
        // QEMU virt ACPI GED, S5 with the sleep enable bit set.
        unsafe {
            (mmio_address(0x100e_001c) as *mut u8).write_volatile(0x34);
        }
        loop {
            unsafe {
                asm!("idle 0");
            }
        }
    }

    fn shutdown_with_status(_success: bool) -> ! {
        Self::shutdown()
    }
}

impl ArchMmu for CurrentArch {
    const PA_BITS: usize = LA64_PA_BITS;
    const RAM_BASE: usize = 0;
    const DEFAULT_MEMORY_END: usize = 0x0ff0_0000;
    const FLUSH_TLB_ON_DROP: bool = true;

    #[inline]
    fn phys_to_virt(pa: PhysAddr) -> VirtAddr {
        VirtAddr::new_raw(DMW_CACHED | pa.0)
    }

    #[inline]
    fn mmio_phys_to_virt(pa: PhysAddr, size: usize) -> VirtAddr {
        assert!(
            pa.0 >= PCI_MMIO_START
                && pa
                    .0
                    .checked_add(size)
                    .map_or(false, |end| end <= PCI_MMIO_END)
        );
        VirtAddr::new_raw(mmio_address(pa.0))
    }

    #[inline]
    fn root_to_token(root_ppn: PhysPageNum) -> usize {
        la64_root_to_token(root_ppn.0)
    }

    #[inline]
    fn token_to_root(token: usize) -> PhysPageNum {
        PhysPageNum(la64_token_to_root(token))
    }

    fn activate_table(root_ppn: PhysPageNum) {
        let token = Self::root_to_token(root_ppn);
        unsafe {
            // 4 KiB pages and three 9-bit directory/page indexes.
            const PWCL: usize = 12 | (9 << 5) | (21 << 10) | (9 << 15) | (30 << 20) | (9 << 25);
            asm!(
                "csrwr {low}, 0x19", // PGDL
                "csrwr {high}, 0x1a", // PGDH
                "csrwr {walk}, 0x1c", // PWCL
                "csrwr $zero, 0x1d", // PWCH
                "csrwr {size}, 0x1e", // STLBPS
                "csrwr {refill}, 0x88", // TLBRENTRY, physical address
                low = inout(reg) token => _,
                high = inout(reg) token => _,
                walk = inout(reg) PWCL => _,
                size = inout(reg) 12usize => _,
                refill = inout(reg) (__loongarch_refill as *const () as usize & LA64_PA_MASK) => _,
            );
        }
        Self::flush_tlb_local(None);
    }

    #[inline]
    fn flush_tlb_local(va: Option<VirtAddr>) {
        match va {
            Some(addr) => unsafe {
                // User mappings are non-global and use ASID 0.
                asm!("dbar 0", "invtlb 0x5, $zero, {va}", va = in(reg) addr.as_raw());
            },
            None => unsafe {
                asm!("dbar 0", "invtlb 0, $zero, $zero");
            },
        }
    }

    #[inline]
    fn flush_tlb_all(va: Option<VirtAddr>) {
        crate::flush_tlb_mask(crate::online_hart_mask() | (1 << cpu_id()), va);
    }

    #[inline]
    fn fence_icache() {
        unsafe {
            asm!("ibar 0");
        }
    }
}

impl ArchSignalFrame for CurrentArch {
    type Context = TrapContext;

    const MINSIGSTKSZ: usize = LA64_MINSIGSTKSZ;
    const FRAME_SIZE: usize = LA64_FRAME_SIZE;
    const SIGRETURN_TRAMPOLINE: &'static [u8] = &LA64_SIGRETURN_TRAMPOLINE;

    fn encode_mcontext(tf: &Self::Context, dst: &mut [u8]) {
        la64_encode_mcontext(tf.sepc, &tf.x, &tf.f, tf.fcc, tf.fcsr, dst);
    }

    fn decode_mcontext(src: &[u8], tf: &mut Self::Context) -> SysResult<()> {
        la64_decode_mcontext(
            src,
            &mut tf.sepc,
            &mut tf.x,
            &mut tf.f,
            &mut tf.fcc,
            &mut tf.fcsr,
        )
    }
}

/// LoongArch64 EIOINTC + PCH-PIC external interrupt controller implementation (PR-32).
impl ArchIrqController for CurrentArch {
    fn init_boot_cpu() {
        irq::init_boot_cpu();
    }

    fn init_secondary_cpu(cpu_id: usize) {
        irq::init_secondary_cpu(cpu_id);
    }

    fn enable_irq(irq_num: u32) {
        irq::enable_irq(irq_num);
    }

    fn disable_irq(irq_num: u32) {
        irq::disable_irq(irq_num);
    }

    fn claim_irq() -> Option<u32> {
        irq::claim_irq()
    }

    fn complete_irq(irq_num: u32) {
        irq::complete_irq(irq_num);
    }
}
impl ArchUserAccess for CurrentArch {}

pub const fn mmio_address(pa: usize) -> usize {
    DMW_UNCACHED | pa
}

pub fn console_putchar(ch: usize) {
    unsafe {
        let uart = mmio_address(UART) as *mut u8;
        while uart.add(5).read_volatile() & 0x20 == 0 {}
        uart.write_volatile(ch as u8);
    }
}

pub fn console_getchar() -> usize {
    unsafe {
        let uart = mmio_address(UART) as *const u8;
        if uart.add(5).read_volatile() & 1 == 0 {
            usize::MAX
        } else {
            uart.read_volatile() as usize
        }
    }
}

#[inline(always)]
pub fn frame_pointer() -> usize {
    let fp: usize;
    unsafe {
        asm!("move {}, $fp", out(reg) fp);
    }
    fp
}

pub fn write_panic_message(w: &mut dyn core::fmt::Write, info: &core::panic::PanicInfo) {
    let _ = write!(w, " msg={}", info.message());
}

pub fn read_ticks() -> usize {
    let ticks: usize;
    unsafe {
        asm!("rdtime.d {}, $zero", out(reg) ticks);
    }
    ticks
}

static TIMER_FREQ: AtomicUsize = AtomicUsize::new(0);

#[inline]
pub fn timer_frequency() -> usize {
    let cached = TIMER_FREQ.load(Ordering::Relaxed);
    if cached != 0 {
        return cached;
    }
    let crystal: usize;
    let scale: usize;
    unsafe {
        asm!(
            "cpucfg {crystal}, {cfg4}",
            "cpucfg {scale}, {cfg5}",
            crystal = out(reg) crystal,
            scale = out(reg) scale,
            cfg4 = in(reg) 4usize,
            cfg5 = in(reg) 5usize,
        );
    }
    let freq = crystal * (scale & 0xffff) / ((scale >> 16) & 0xffff);
    TIMER_FREQ.store(freq, Ordering::Relaxed);
    freq
}

pub fn set_timer_frequency(_freq: usize) {}

pub fn set_timer(deadline: usize) {
    let ticks = deadline.saturating_sub(read_ticks()).max(4);
    unsafe {
        asm!(
            "csrwr {clear}, 0x44",
            "csrwr {config}, 0x41",
            clear = inout(reg) 1usize => _,
            config = inout(reg) (ticks & !3 | 1) => _,
        );
    }
}

pub fn enable_timer_interrupt() {
    unsafe {
        asm!(
            "csrxchg {bits}, {mask}, 0x4",
            bits = inout(reg) (1usize << 11) => _,
            mask = in(reg) (1usize << 11),
        );
    }
}

fn user_status() -> usize {
    3 | (1 << 2) // PRMD.PPLV=3, PRMD.PIE=1
}

extern "C" {
    fn __loongarch_refill();
    fn __loongarch_kernel_trap();
    fn __loongarch_restore(cx: *mut TrapContext, token: usize) -> !;
}

pub fn install_kernel_trap(_handler: usize) {
    unsafe {
        asm!("csrwr {}, 0xc", inout(reg) __loongarch_kernel_trap as *const () as usize => _);
    }
}

pub fn handle_software_interrupt() {
    #[cfg(feature = "smp")]
    smp::clear_local_ipi();
}

pub fn trap_info() -> (TrapCause, usize, usize) {
    let estat: usize;
    let badv: usize;
    let era: usize;
    unsafe {
        asm!(
            "csrrd {}, 0x5",
            "csrrd {}, 0x7",
            "csrrd {}, 0x6",
            out(reg) estat,
            out(reg) badv,
            out(reg) era,
        );
    }
    let cause = match (estat >> 16) & 0x3f {
        0 if estat & (1 << 11) != 0 => TrapCause::TimerInterrupt,
        0 if estat & (1 << 12) != 0 => TrapCause::SoftwareInterrupt,
        0 if estat & 0x3fc != 0 => TrapCause::ExternalInterrupt(((estat >> 2) & 0xff) as u32),
        1 | 5 => TrapCause::LoadPageFault,
        2 | 4 => TrapCause::StorePageFault,
        3 | 6 => TrapCause::InstructionPageFault,
        7..=10 => TrapCause::AccessFault,
        11 => TrapCause::Syscall,
        12 => TrapCause::Breakpoint,
        18 => TrapCause::FloatingPoint,
        13..=17 | 19 => TrapCause::IllegalInstruction,
        _ => TrapCause::Unknown(estat),
    };
    (cause, badv, era)
}

pub unsafe fn return_to_user(
    cx: *mut TrapContext,
    _: usize,
    token: usize,
    before_return: fn(),
) -> ! {
    before_return();
    #[cfg(feature = "smp")]
    smp::enter_user();
    __loongarch_restore(cx, token)
}
