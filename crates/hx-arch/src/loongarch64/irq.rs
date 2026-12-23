//! LoongArch64 EIOINTC + PCH-PIC external interrupt controller driver for QEMU `virt`.
//!
//! Routes external IRQs (0..64) from the PCH-PIC (`0x1000_0000`) through the CPU's
//! extended I/O interrupt controller (EIOINTC IOCSRs) to hardware interrupt line `HWI0`
//! (`ECFG.LIE` bit 2).

use super::mmio_address;
use core::arch::asm;

const PCH_PIC_BASE: usize = 0x1000_0000;
const PCH_PIC_MASK_LO: usize = 0x020;
const PCH_PIC_MASK_HI: usize = 0x024;
const PCH_PIC_HTMSI_EN_LO: usize = 0x040;
const PCH_PIC_HTMSI_EN_HI: usize = 0x044;
const PCH_PIC_EDGE_LO: usize = 0x060;
const PCH_PIC_EDGE_HI: usize = 0x064;
const PCH_PIC_CLR_LO: usize = 0x080;
const PCH_PIC_CLR_HI: usize = 0x084;
const PCH_PIC_HTMSI_VEC: usize = 0x200;

const IOCSR_MISC_FUNC: usize = 0x0420;
const IOCSR_EXTIOI_MAP_BASE: usize = 0x14c0;
const IOCSR_EXTIOI_EN_BASE: usize = 0x1600;
const IOCSR_EXTIOI_ISR_BASE: usize = 0x1800;
const IOCSR_EXTIOI_ROUTE_BASE: usize = 0x1c00;
const EXTIOI_EN_BIT: u64 = 1 << 48;
const MAX_IRQ: u32 = 64;

#[inline]
unsafe fn pic_read32(offset: usize) -> u32 {
    ((mmio_address(PCH_PIC_BASE) + offset) as *const u32).read_volatile()
}

#[inline]
unsafe fn pic_write32(offset: usize, val: u32) {
    ((mmio_address(PCH_PIC_BASE) + offset) as *mut u32).write_volatile(val);
}

#[inline]
unsafe fn pic_write8(offset: usize, val: u8) {
    ((mmio_address(PCH_PIC_BASE) + offset) as *mut u8).write_volatile(val);
}

#[inline]
unsafe fn iocsr_read64(addr: usize) -> u64 {
    let val: u64;
    asm!("iocsrrd.d {}, {}", out(reg) val, in(reg) addr, options(nomem, nostack));
    val
}

#[inline]
unsafe fn iocsr_write64(addr: usize, val: u64) {
    asm!("iocsrwr.d {}, {}", in(reg) val, in(reg) addr, options(nomem, nostack));
}

#[inline]
unsafe fn iocsr_write8(addr: usize, val: u8) {
    asm!("iocsrwr.b {}, {}", in(reg) val as usize, in(reg) addr, options(nomem, nostack));
}

pub fn init_boot_cpu() {
    unsafe {
        // Enable EIOINTC mode in MISC_FUNC.
        let misc = iocsr_read64(IOCSR_MISC_FUNC);
        iocsr_write64(IOCSR_MISC_FUNC, misc | EXTIOI_EN_BIT);
        // Map EIOINTC vectors 0..63 to CPU IP0 (HWI0, ECFG bit 2).
        iocsr_write8(IOCSR_EXTIOI_MAP_BASE, 0x01);
        iocsr_write8(IOCSR_EXTIOI_MAP_BASE + 1, 0x01);
        // Mask all PCH-PIC lines and clear pending EIOINTC status until explicitly enabled.
        pic_write32(PCH_PIC_MASK_LO, u32::MAX);
        pic_write32(PCH_PIC_MASK_HI, u32::MAX);
        pic_write32(PCH_PIC_EDGE_LO, 0);
        pic_write32(PCH_PIC_EDGE_HI, 0);
        iocsr_write64(IOCSR_EXTIOI_EN_BASE, 0);
        iocsr_write64(IOCSR_EXTIOI_ISR_BASE, u64::MAX);
        // Enable HWI0 (bit 2) in ECFG (CSR 0x4).
        asm!(
            "csrxchg {bits}, {mask}, 0x4",
            bits = inout(reg) (1usize << 2) => _,
            mask = in(reg) (1usize << 2),
        );
    }
}

pub fn init_secondary_cpu(_cpu_id: usize) {
    unsafe {
        asm!(
            "csrxchg {bits}, {mask}, 0x4",
            bits = inout(reg) (1usize << 2) => _,
            mask = in(reg) (1usize << 2),
        );
    }
}

pub fn enable_irq(irq: u32) {
    if irq >= MAX_IRQ {
        return;
    }
    let idx = irq as usize;
    unsafe {
        // Route vector -> CPU 0 and enable in EIOINTC.
        iocsr_write8(IOCSR_EXTIOI_ROUTE_BASE + idx, 0);
        let en = iocsr_read64(IOCSR_EXTIOI_EN_BASE);
        iocsr_write64(IOCSR_EXTIOI_EN_BASE, en | (1u64 << irq));

        // Route PCH-PIC IRQ to matching EIOINTC vector and unmask.
        pic_write8(PCH_PIC_HTMSI_VEC + idx, irq as u8);
        let (htmsi_off, mask_off, bit) = if irq < 32 {
            (PCH_PIC_HTMSI_EN_LO, PCH_PIC_MASK_LO, 1u32 << irq)
        } else {
            (PCH_PIC_HTMSI_EN_HI, PCH_PIC_MASK_HI, 1u32 << (irq - 32))
        };
        pic_write32(htmsi_off, pic_read32(htmsi_off) | bit);
        pic_write32(mask_off, pic_read32(mask_off) & !bit);
    }
}

pub fn disable_irq(irq: u32) {
    if irq >= MAX_IRQ {
        return;
    }
    unsafe {
        let (mask_off, bit) = if irq < 32 {
            (PCH_PIC_MASK_LO, 1u32 << irq)
        } else {
            (PCH_PIC_MASK_HI, 1u32 << (irq - 32))
        };
        pic_write32(mask_off, pic_read32(mask_off) | bit);
        let en = iocsr_read64(IOCSR_EXTIOI_EN_BASE);
        iocsr_write64(IOCSR_EXTIOI_EN_BASE, en & !(1u64 << irq));
    }
}

pub fn claim_irq() -> Option<u32> {
    let pending = unsafe { iocsr_read64(IOCSR_EXTIOI_ISR_BASE) };
    if pending == 0 {
        None
    } else {
        Some(pending.trailing_zeros())
    }
}

pub fn complete_irq(irq: u32) {
    if irq >= MAX_IRQ {
        return;
    }
    unsafe {
        let (clr_off, bit) = if irq < 32 {
            (PCH_PIC_CLR_LO, 1u32 << irq)
        } else {
            (PCH_PIC_CLR_HI, 1u32 << (irq - 32))
        };
        pic_write32(clr_off, bit);
        iocsr_write64(IOCSR_EXTIOI_ISR_BASE, 1u64 << irq);
    }
}
