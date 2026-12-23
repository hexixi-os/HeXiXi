use super::{read_ticks, sbi, timer_frequency};
use crate::traits::MAX_CPUS;
use core::sync::atomic::{fence, AtomicBool, AtomicUsize, Ordering};
use hx_mm_types::{VirtAddr, PAGE_SIZE};

pub const MAX_HARTS: usize = MAX_CPUS;
const SUPPORTED_HARTS: usize = (1 << MAX_HARTS) - 1;

static ONLINE: AtomicUsize = AtomicUsize::new(0);
static NEXT_HART: AtomicUsize = AtomicUsize::new(0);
static SECONDARY_ENTRY: AtomicUsize = AtomicUsize::new(0);
static RFENCE_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

pub fn online_hart_mask() -> usize {
    ONLINE.load(Ordering::Acquire)
}

pub fn mark_cpu_online(hart: usize) {
    ONLINE.fetch_or(1 << hart, Ordering::Release);
}

pub fn boot(configured: usize, kernel_token: usize, secondary_entry: fn(usize) -> !) {
    extern "C" {
        fn _start_secondary();
    }
    SECONDARY_ENTRY.store(secondary_entry as usize, Ordering::Release);
    let boot_hart = super::hart_id();
    let local = 1 << boot_hart;
    let requested = (configured & SUPPORTED_HARTS) | local;
    ONLINE.store(local, Ordering::Release);
    for hart in 0..MAX_HARTS {
        if (requested & !local) & (1 << hart) != 0 {
            let entry_pa = crate::kernel_virt_to_phys(_start_secondary as usize).0;
            sbi::hart_start(hart, entry_pa, kernel_token)
                .unwrap_or_else(|error| panic!("SBI hart_start({}) returned {}", hart, error));
        }
    }
    let start = read_ticks();
    while ONLINE.load(Ordering::Acquire) != requested {
        assert!(
            read_ticks().wrapping_sub(start) < timer_frequency() * 2,
            "SMP boot timed out, expected harts {:#x}, online {:#x}",
            requested,
            ONLINE.load(Ordering::Relaxed)
        );
        core::hint::spin_loop();
    }
    // Assign the first fork to the hart after the boot hart in the online set.
    NEXT_HART.store(
        (requested & (local - 1)).count_ones() as usize + 1,
        Ordering::Relaxed,
    );
}

#[no_mangle]
extern "C" fn rust_secondary(kernel_token: usize) -> ! {
    let raw = SECONDARY_ENTRY.load(Ordering::Acquire);
    assert_ne!(raw, 0, "secondary CPU entry not registered");
    let entry: fn(usize) -> ! = unsafe { core::mem::transmute(raw) };
    entry(kernel_token)
}

pub fn next_hart() -> usize {
    let mut mask = ONLINE.load(Ordering::Acquire);
    let slot = NEXT_HART.fetch_add(1, Ordering::Relaxed) % mask.count_ones() as usize;
    for _ in 0..slot {
        mask &= mask - 1;
    }
    mask.trailing_zeros() as usize
}

pub(crate) fn flush_remote(cpu_mask: usize, va: Option<VirtAddr>) {
    let remote = ONLINE.load(Ordering::Acquire) & cpu_mask;
    if remote != 0 {
        // Keep only one synchronous RFENCE in the firmware at a time. Other
        // harts stay in S-mode and can still receive the M-mode fence interrupt.
        while RFENCE_IN_PROGRESS
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        // Publish the PTE writes even for a remote-only request.
        fence(Ordering::SeqCst);
        let res = match va {
            Some(addr) => sbi::remote_sfence_vma_page(remote, addr.as_raw() & !(PAGE_SIZE - 1)),
            None => sbi::remote_sfence_vma(remote),
        };
        RFENCE_IN_PROGRESS.store(false, Ordering::Release);
        res.unwrap_or_else(|error| panic!("SBI remote_sfence_vma returned {}", error));
    }
}

pub(super) fn send_ipi(cpu_mask: usize) {
    let target = cpu_mask & ONLINE.load(Ordering::Acquire);
    if target != 0 {
        let _ = sbi::send_ipi(target);
    }
}
