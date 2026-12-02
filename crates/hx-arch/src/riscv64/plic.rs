//! RISC-V64 PLIC (Platform-Level Interrupt Controller) driver for QEMU `virt`.
//!
//! QEMU `virt` PLIC layout (`0x0c00_0000`, 4 MiB):
//! - Priority registers:   `base + irq * 4` (`1..=1023`)
//! - Enable bits (per ctx): `base + 0x2000 + ctx * 0x80 + (irq / 32) * 4`
//! - Priority threshold:   `base + 0x20_0000 + ctx * 0x1000`
//! - Claim / Complete:     `base + 0x20_0004 + ctx * 0x1000`
//!
//! Each hart has M-mode context `2 * hart` and S-mode context `2 * hart + 1`.

use super::{hart_id, mmio_address};
use riscv::register::sie;

pub const PLIC_BASE: usize = 0x0c00_0000;
pub const PLIC_SIZE: usize = 0x0040_0000;

const PRIORITY_OFFSET: usize = 0x0000;
const ENABLE_OFFSET: usize = 0x2000;
const ENABLE_STRIDE: usize = 0x80;
const CONTEXT_OFFSET: usize = 0x20_0000;
const CONTEXT_STRIDE: usize = 0x1000;
const THRESHOLD_OFFSET: usize = 0x0;
const CLAIM_OFFSET: usize = 0x4;
const MAX_IRQ: u32 = 128;

#[inline]
const fn s_context(cpu_id: usize) -> usize {
    cpu_id * 2 + 1
}

#[inline]
unsafe fn read32(offset: usize) -> u32 {
    ((mmio_address(PLIC_BASE) + offset) as *const u32).read_volatile()
}

#[inline]
unsafe fn write32(offset: usize, val: u32) {
    ((mmio_address(PLIC_BASE) + offset) as *mut u32).write_volatile(val);
}

pub fn init_cpu(cpu_id: usize) {
    let ctx = s_context(cpu_id);
    unsafe {
        // Accept all external interrupts with priority > 0.
        write32(CONTEXT_OFFSET + ctx * CONTEXT_STRIDE + THRESHOLD_OFFSET, 0);
        sie::set_sext();
    }
}

pub fn enable_irq(irq: u32) {
    if irq == 0 || irq >= MAX_IRQ {
        return;
    }
    let ctx = s_context(hart_id());
    let word_off = ENABLE_OFFSET + ctx * ENABLE_STRIDE + ((irq as usize) / 32) * 4;
    let bit = 1u32 << (irq % 32);
    unsafe {
        write32(PRIORITY_OFFSET + (irq as usize) * 4, 1);
        let cur = read32(word_off);
        write32(word_off, cur | bit);
    }
}

pub fn disable_irq(irq: u32) {
    if irq == 0 || irq >= MAX_IRQ {
        return;
    }
    let ctx = s_context(hart_id());
    let word_off = ENABLE_OFFSET + ctx * ENABLE_STRIDE + ((irq as usize) / 32) * 4;
    let bit = 1u32 << (irq % 32);
    unsafe {
        let cur = read32(word_off);
        write32(word_off, cur & !bit);
        write32(PRIORITY_OFFSET + (irq as usize) * 4, 0);
    }
}

pub fn claim_irq() -> Option<u32> {
    let ctx = s_context(hart_id());
    let irq = unsafe { read32(CONTEXT_OFFSET + ctx * CONTEXT_STRIDE + CLAIM_OFFSET) };
    if irq == 0 {
        None
    } else {
        Some(irq)
    }
}

pub fn complete_irq(irq: u32) {
    if irq == 0 {
        return;
    }
    let ctx = s_context(hart_id());
    unsafe {
        write32(CONTEXT_OFFSET + ctx * CONTEXT_STRIDE + CLAIM_OFFSET, irq);
    }
}
