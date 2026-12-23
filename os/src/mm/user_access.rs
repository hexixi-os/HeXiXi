//! Access to physical memory that another hart may be modifying in userspace.
//!
//! All architecture-specific inline assembly and SMP barriers live in
//! `hx-arch::ArchUserAccess`; this module provides typed kernel wrappers.

use crate::arch::{ArchUserAccess, CurrentArch};

/// A plain syscall ABI value that can be read from and written to user memory.
///
/// Implementations must accept all bit patterns and avoid padding. Under SMP,
/// they delegate to `hx-arch::ArchUserAccess` for every field.
pub(crate) unsafe trait UserValue: Copy {
    /// `src` must point to a readable, aligned user value in the kernel direct map.
    unsafe fn load(src: *const Self) -> Self;
    /// `dst` must point to a writable, aligned user value in the kernel direct map.
    unsafe fn store(dst: *mut Self, value: Self);
}

macro_rules! delegate_user_scalar {
    ($($ty:ty => $load:ident, $store:ident);+ $(;)?) => {$(
        unsafe impl UserValue for $ty {
            #[inline]
            unsafe fn load(src: *const Self) -> Self {
                CurrentArch::$load(src)
            }

            #[inline]
            unsafe fn store(dst: *mut Self, value: Self) {
                CurrentArch::$store(dst, value);
            }
        }
    )+};
}

delegate_user_scalar! {
    u8 => load_user_u8, store_user_u8;
    u16 => load_user_u16, store_user_u16;
    u32 => load_user_u32, store_user_u32;
    i32 => load_user_i32, store_user_i32;
    u64 => load_user_u64, store_user_u64;
    i64 => load_user_i64, store_user_i64;
    usize => load_user_usize, store_user_usize;
}

unsafe impl UserValue for [usize; 2] {
    #[inline]
    unsafe fn load(src: *const Self) -> Self {
        let p = src as *const usize;
        [usize::load(p), usize::load(p.add(1))]
    }

    #[inline]
    unsafe fn store(dst: *mut Self, value: Self) {
        let p = dst as *mut usize;
        usize::store(p, value[0]);
        usize::store(p.add(1), value[1]);
    }
}

/// Copy between physical byte ranges, either of which may be exposed to userspace.
/// Both ranges must be valid for `len` bytes and may overlap.
#[inline]
pub(crate) unsafe fn copy_live_bytes(src: *const u8, dst: *mut u8, len: usize) {
    CurrentArch::copy_live_bytes(src, dst, len);
}

/// Zero a writable `len`-byte physical range that may be exposed to userspace.
#[inline]
pub(crate) unsafe fn zero_live_bytes(dst: *mut u8, len: usize) {
    CurrentArch::zero_user_raw(dst, len);
}
