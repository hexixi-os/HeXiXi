//! RISC-V64 SMP-safe live user physical memory access.

use super::CurrentArch;
use crate::traits::ArchUserAccess;

macro_rules! rv64_user_scalar {
    ($load_fn:ident, $store_fn:ident, $ty:ty => $load_insn:literal, $store_insn:literal) => {
        #[inline]
        unsafe fn $load_fn(src_phys: *const $ty) -> $ty {
            let value: usize;
            core::arch::asm!(
                concat!($load_insn, " {value}, 0({src})"),
                value = lateout(reg) value,
                src = in(reg) src_phys,
                options(nostack),
            );
            value as $ty
        }

        #[inline]
        unsafe fn $store_fn(dst_phys: *mut $ty, val: $ty) {
            core::arch::asm!(
                concat!($store_insn, " {value}, 0({dst})"),
                value = in(reg) val as usize,
                dst = in(reg) dst_phys,
                options(nostack),
            );
        }
    };
}

impl ArchUserAccess for CurrentArch {
    #[inline]
    unsafe fn copy_live_bytes(src: *const u8, dst: *mut u8, len: usize) {
        if src == dst as *const u8 {
            return;
        }
        if (dst as usize).wrapping_sub(src as usize) < len {
            for i in (0..len).rev() {
                Self::store_user_u8(dst.add(i), Self::load_user_u8(src.add(i)));
            }
        } else {
            for i in 0..len {
                Self::store_user_u8(dst.add(i), Self::load_user_u8(src.add(i)));
            }
        }
    }

    #[inline]
    unsafe fn zero_user_raw(dst_phys: *mut u8, len: usize) {
        for i in 0..len {
            Self::store_user_u8(dst_phys.add(i), 0);
        }
    }

    rv64_user_scalar!(load_user_u8, store_user_u8, u8 => "lbu", "sb");
    rv64_user_scalar!(load_user_u16, store_user_u16, u16 => "lhu", "sh");
    rv64_user_scalar!(load_user_u32, store_user_u32, u32 => "lwu", "sw");
    rv64_user_scalar!(load_user_i32, store_user_i32, i32 => "lw", "sw");
    rv64_user_scalar!(load_user_u64, store_user_u64, u64 => "ld", "sd");
    rv64_user_scalar!(load_user_i64, store_user_i64, i64 => "ld", "sd");
    rv64_user_scalar!(load_user_usize, store_user_usize, usize => "ld", "sd");
}
