//! LoongArch64 user physical memory access (single-hart; SMP atomic access arrives in PR-33).

use super::CurrentArch;
use crate::traits::ArchUserAccess;

impl ArchUserAccess for CurrentArch {
    #[inline]
    unsafe fn copy_from_user_raw(src_phys: *const u8, dst: *mut u8, len: usize) {
        core::ptr::copy(src_phys, dst, len);
    }

    #[inline]
    unsafe fn copy_to_user_raw(src: *const u8, dst_phys: *mut u8, len: usize) {
        core::ptr::copy(src, dst_phys, len);
    }

    #[inline]
    unsafe fn copy_live_bytes(src: *const u8, dst: *mut u8, len: usize) {
        core::ptr::copy(src, dst, len);
    }

    #[inline]
    unsafe fn zero_user_raw(dst_phys: *mut u8, len: usize) {
        dst_phys.write_bytes(0, len);
    }

    #[inline]
    unsafe fn load_user_u8(src_phys: *const u8) -> u8 {
        src_phys.read()
    }
    #[inline]
    unsafe fn store_user_u8(dst_phys: *mut u8, val: u8) {
        dst_phys.write(val);
    }
    #[inline]
    unsafe fn load_user_u16(src_phys: *const u16) -> u16 {
        src_phys.read()
    }
    #[inline]
    unsafe fn store_user_u16(dst_phys: *mut u16, val: u16) {
        dst_phys.write(val);
    }
    #[inline]
    unsafe fn load_user_u32(src_phys: *const u32) -> u32 {
        src_phys.read()
    }
    #[inline]
    unsafe fn store_user_u32(dst_phys: *mut u32, val: u32) {
        dst_phys.write(val);
    }
    #[inline]
    unsafe fn load_user_i32(src_phys: *const i32) -> i32 {
        src_phys.read()
    }
    #[inline]
    unsafe fn store_user_i32(dst_phys: *mut i32, val: i32) {
        dst_phys.write(val);
    }
    #[inline]
    unsafe fn load_user_u64(src_phys: *const u64) -> u64 {
        src_phys.read()
    }
    #[inline]
    unsafe fn store_user_u64(dst_phys: *mut u64, val: u64) {
        dst_phys.write(val);
    }
    #[inline]
    unsafe fn load_user_i64(src_phys: *const i64) -> i64 {
        src_phys.read()
    }
    #[inline]
    unsafe fn store_user_i64(dst_phys: *mut i64, val: i64) {
        dst_phys.write(val);
    }
    #[inline]
    unsafe fn load_user_usize(src_phys: *const usize) -> usize {
        src_phys.read()
    }
    #[inline]
    unsafe fn store_user_usize(dst_phys: *mut usize, val: usize) {
        dst_phys.write(val);
    }
}
