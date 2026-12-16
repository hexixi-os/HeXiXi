//! LoongArch64 SMP boot, IOCSR IPI mailbox wakeup, and remote TLB shootdown for QEMU `virt`.

use super::{cpu_id, read_ticks, timer_frequency, CurrentArch};
use crate::codec::LA64_PA_MASK;
use crate::traits::{ArchMmu, MAX_CPUS};
use core::arch::asm;
use core::sync::atomic::{AtomicUsize, Ordering};
use hx_mm_types::{VirtAddr, PAGE_SIZE};

pub const MAX_HARTS: usize = MAX_CPUS;
const SUPPORTED_HARTS: usize = (1 << MAX_HARTS) - 1;

const IOCSR_IPI_EN: usize = 0x1004;
const IOCSR_IPI_CLEAR: usize = 0x100c;
const IOCSR_IPI_SEND: usize = 0x1040;
const IOCSR_MAIL_SEND: usize = 0x1048;

static ONLINE: AtomicUsize = AtomicUsize::new(1);
static NEXT_HART: AtomicUsize = AtomicUsize::new(0);
static SECONDARY_ENTRY: AtomicUsize = AtomicUsize::new(0);
static SECONDARY_TOKEN: AtomicUsize = AtomicUsize::new(0);

const IN_USER: usize = 1;
const FLUSH_ALL: usize = 2;
const FLUSH_PAGE: usize = 4;
const FLUSH_PENDING: usize = FLUSH_ALL | FLUSH_PAGE;
static CPU_STATE: [AtomicUsize; MAX_HARTS] = [
    AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0),
    AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0),
];

pub(super) fn enter_kernel() {
    // After leaving user mode, the hart accesses user pages through the direct map.
    // It can acknowledge immediately. The restore stub still flushes before any user access.
    let request = CPU_STATE[cpu_id()].swap(0, Ordering::AcqRel);
    if request & FLUSH_ALL != 0 {
        CurrentArch::flush_tlb_local(None);
    } else if request & FLUSH_PAGE != 0 {
        CurrentArch::flush_tlb_local(Some(VirtAddr::new_raw(request & !(PAGE_SIZE - 1))));
    }
}

pub(super) fn enter_user() {
    // Order any remote PTE updates before the unconditional flush in the restore stub.
    CPU_STATE[cpu_id()].swap(IN_USER, Ordering::AcqRel);
}

#[inline]
unsafe fn iocsr_write32(addr: usize, val: u32) {
    asm!("iocsrwr.w {}, {}", in(reg) val as usize, in(reg) addr, options(nomem, nostack));
}

#[inline]
unsafe fn iocsr_write64(addr: usize, val: u64) {
    asm!("iocsrwr.d {}, {}", in(reg) val, in(reg) addr, options(nomem, nostack));
}

pub fn online_hart_mask() -> usize {
    ONLINE.load(Ordering::Acquire)
}

pub fn mark_cpu_online(hart: usize) {
    ONLINE.fetch_or(1 << hart, Ordering::Release);
}

pub fn enable_local_ipi() {
    unsafe {
        iocsr_write32(IOCSR_IPI_CLEAR, u32::MAX);
        iocsr_write32(IOCSR_IPI_EN, u32::MAX);
        // Enable IPI (bit 12) in ECFG (CSR 0x4).
        asm!(
            "csrxchg {bits}, {mask}, 0x4",
            bits = inout(reg) (1usize << 12) => _,
            mask = in(reg) (1usize << 12),
        );
    }
}

pub fn clear_local_ipi() {
    unsafe {
        iocsr_write32(IOCSR_IPI_CLEAR, u32::MAX);
    }
}

unsafe fn mail_send(cpu: usize, entry: u64) {
    // LoongArch IOCSR_MAIL_SEND: [63:32]=data, [31]=block, [25:16]=cpu, [4:2]=mbox_word
    let lo = ((entry & 0xffff_ffff) << 32) | (1u64 << 31) | ((cpu as u64) << 16);
    let hi = ((entry >> 32) << 32) | (1u64 << 31) | ((cpu as u64) << 16) | (1u64 << 2);
    iocsr_write64(IOCSR_MAIL_SEND, lo);
    iocsr_write64(IOCSR_MAIL_SEND, hi);
}

unsafe fn ipi_send_one(cpu: usize, action: u32) {
    let cmd = (1u32 << 31) | ((cpu as u32) << 16) | (action & 0x1f);
    iocsr_write32(IOCSR_IPI_SEND, cmd);
}

pub fn boot(configured: usize, kernel_token: usize, secondary_entry: fn(usize) -> !) {
    extern "C" {
        fn _start_secondary();
    }
    SECONDARY_ENTRY.store(secondary_entry as usize, Ordering::Release);
    SECONDARY_TOKEN.store(kernel_token, Ordering::Release);
    enable_local_ipi();

    let boot_cpu = cpu_id();
    let local = 1usize << boot_cpu;
    let requested = (configured & SUPPORTED_HARTS) | local;
    ONLINE.store(local, Ordering::Release);

    let entry_pa = (_start_secondary as *const () as usize & LA64_PA_MASK) as u64;
    for cpu in 0..MAX_HARTS {
        if (requested & !local) & (1usize << cpu) != 0 {
            unsafe {
                mail_send(cpu, entry_pa);
                ipi_send_one(cpu, 0);
            }
        }
    }

    let start = read_ticks();
    while ONLINE.load(Ordering::Acquire) != requested {
        assert!(
            read_ticks().wrapping_sub(start) < timer_frequency() * 2,
            "LA64 SMP boot timed out, expected cpus {:#x}, online {:#x}",
            requested,
            ONLINE.load(Ordering::Relaxed)
        );
        core::hint::spin_loop();
    }
    NEXT_HART.store(
        (requested & (local - 1)).count_ones() as usize + 1,
        Ordering::Relaxed,
    );
}

#[no_mangle]
extern "C" fn rust_la_secondary() -> ! {
    enable_local_ipi();
    let raw = SECONDARY_ENTRY.load(Ordering::Acquire);
    let token = SECONDARY_TOKEN.load(Ordering::Acquire);
    assert_ne!(raw, 0, "LA64 secondary CPU entry not registered");
    let entry: fn(usize) -> ! = unsafe { core::mem::transmute(raw) };
    entry(token)
}

pub fn next_hart() -> usize {
    let mut mask = ONLINE.load(Ordering::Acquire);
    let slot = NEXT_HART.fetch_add(1, Ordering::Relaxed) % mask.count_ones() as usize;
    for _ in 0..slot {
        mask &= mask - 1;
    }
    mask.trailing_zeros() as usize
}

pub fn send_ipi(cpu_mask: usize) {
    let target = cpu_mask & ONLINE.load(Ordering::Acquire);
    for cpu in 0..MAX_HARTS {
        if target & (1usize << cpu) != 0 {
            unsafe {
                ipi_send_one(cpu, 0);
            }
        }
    }
}

pub(crate) fn flush_remote(cpu_mask: usize, va: Option<VirtAddr>) {
    let remote = ONLINE.load(Ordering::Acquire) & cpu_mask;
    let request = va.map_or(FLUSH_ALL, |addr| (addr.as_raw() & !(PAGE_SIZE - 1)) | FLUSH_PAGE);
    let mut targets = 0;
    for (cpu, state) in CPU_STATE.iter().enumerate() {
        if remote & (1 << cpu) == 0 {
            continue;
        }
        let previous = state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |old| {
                let pending = old & !IN_USER;
                // Requests for different pages can race on the same target.
                let merged = if pending == 0 || pending == request {
                    request
                } else {
                    FLUSH_ALL
                };
                Some((old & IN_USER) | merged)
            })
            .unwrap();
        if previous & IN_USER != 0 {
            targets |= 1 << cpu;
        }
    }
    send_ipi(targets);
    for (cpu, state) in CPU_STATE.iter().enumerate() {
        if targets & (1 << cpu) != 0 {
            // Wait only for harts that can still use the old user translation. A
            // hart joining the wait from kernel mode cannot create a dependency
            // here, even when its caller is holding an address-space lock.
            while {
                let current = state.load(Ordering::Acquire);
                current & IN_USER != 0 && current & FLUSH_PENDING != 0
            } {
                core::hint::spin_loop();
            }
        }
    }
}
