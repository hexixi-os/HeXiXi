//! Pure-Rust architectural bit codecs (PTE & Linux LP64 signal mcontext).
//!
//! Keeping these bit-level encoders/decoders pure allows both RV64 and LA64
//! codecs to be verified on the host with `cargo test -p hx-arch`.

use hx_abi::{Errno, SysResult};
use hx_mm_types::{PhysPageNum, PteCodec, PteFlags, RawPte};

// ---------------------------------------------------------------------------
// RISC-V64 Sv39 PTE codec
// ---------------------------------------------------------------------------

pub const RV64_PA_BITS: usize = 56;
pub const RV64_PPN_MASK: usize = (1usize << 44) - 1;

pub struct Rv64PteCodec<const SMP_AD: bool>;

impl<const SMP_AD: bool> PteCodec for Rv64PteCodec<SMP_AD> {
    fn encode_leaf(ppn: PhysPageNum, flags: PteFlags) -> RawPte {
        RawPte(rv64_encode_pte(ppn.0, flags, SMP_AD))
    }

    fn encode_dir(ppn: PhysPageNum) -> RawPte {
        RawPte(rv64_encode_dir(ppn.0))
    }

    fn decode(raw: RawPte) -> (PhysPageNum, PteFlags) {
        rv64_decode_pte(raw.0)
    }
}

#[inline]
pub const fn rv64_root_to_token(ppn: usize) -> usize {
    (8usize << 60) | (ppn & RV64_PPN_MASK)
}

#[inline]
pub const fn rv64_token_to_root(token: usize) -> usize {
    token & RV64_PPN_MASK
}

#[inline]
pub const fn rv64_encode_dir(ppn: usize) -> usize {
    (ppn << 10) | (PteFlags::V.bits() as usize)
}

#[inline]
pub const fn rv64_encode_pte(ppn: usize, flags: PteFlags, smp_prepopulate_ad: bool) -> usize {
    // Under SMP, pre-set A (and D for writable leaves) so hardware A/D updates
    // never race with supervisor PTE updates. Non-leaf entries omit A/D.
    let mut bits = flags.bits() as usize;
    if smp_prepopulate_ad && (bits & 0b1110 != 0) {
        bits |= 1 << 6; // A
        if bits & (1 << 2) != 0 {
            bits |= 1 << 7; // D
        }
    }
    (ppn << 10) | bits
}

#[inline]
pub const fn rv64_decode_pte(raw: usize) -> (PhysPageNum, PteFlags) {
    let ppn = PhysPageNum((raw >> 10) & RV64_PPN_MASK);
    let flags = PteFlags::from_bits_truncate(raw as u8);
    (ppn, flags)
}

// ---------------------------------------------------------------------------
// LoongArch64 3-level PTE codec
// ---------------------------------------------------------------------------

pub const LA64_PA_BITS: usize = 48;
pub const LA64_PA_MASK: usize = (1usize << LA64_PA_BITS) - 1;

pub struct La64PteCodec;

impl PteCodec for La64PteCodec {
    fn encode_leaf(ppn: PhysPageNum, flags: PteFlags) -> RawPte {
        RawPte(la64_encode_pte(ppn.0, flags))
    }

    fn encode_dir(ppn: PhysPageNum) -> RawPte {
        RawPte(la64_encode_dir(ppn.0))
    }

    fn decode(raw: RawPte) -> (PhysPageNum, PteFlags) {
        la64_decode_pte(raw.0)
    }
}

#[inline]
pub const fn la64_root_to_token(ppn: usize) -> usize {
    ppn << 12
}

#[inline]
pub const fn la64_token_to_root(token: usize) -> usize {
    token >> 12
}

#[inline]
pub const fn la64_encode_dir(ppn: usize) -> usize {
    ppn << 12
}

/// Common V/R/W/X/U/G/A/D are software flags shared with the VM.
/// Physical leaf entries use LoongArch's hardware PTE layout.
#[inline]
pub const fn la64_encode_pte(ppn: usize, flags: PteFlags) -> usize {
    let raw = flags.bits();
    let mut entry = (ppn << 12) | 1 | (1 << 4) | (1 << 7); // V, coherent MAT, P
    if raw & (1 << 1) == 0 {
        entry |= 1 << 61; // NR
    }
    if raw & (1 << 2) != 0 {
        entry |= (1 << 1) | (1 << 8); // D, W
    }
    if raw & (1 << 3) == 0 {
        entry |= 1 << 62; // NX
    }
    if raw & (1 << 4) != 0 {
        entry |= 3 << 2; // PLV3
    }
    if raw & (1 << 5) != 0 {
        entry |= 1 << 6; // G
    }
    entry
}

#[inline]
pub const fn la64_decode_pte(entry: usize) -> (PhysPageNum, PteFlags) {
    let ppn = PhysPageNum((entry & LA64_PA_MASK) >> 12);
    if entry == 0 {
        return (ppn, PteFlags::empty());
    }
    if entry & 1 == 0 {
        // Non-empty directory entry holds a physical table address only.
        return (ppn, PteFlags::V);
    }
    let mut flags: u8 = 1; // V
    if entry & (1 << 61) == 0 {
        flags |= 1 << 1; // R
    }
    if entry & (1 << 1) != 0 {
        flags |= 1 << 2; // W
    }
    if entry & (1 << 62) == 0 {
        flags |= 1 << 3; // X
    }
    if entry & (3 << 2) == 3 << 2 {
        flags |= 1 << 4; // U
    }
    if entry & (1 << 6) != 0 {
        flags |= 1 << 5; // G
    }
    (ppn, PteFlags::from_bits_truncate(flags))
}

// ---------------------------------------------------------------------------
// Linux LP64 rt_sigframe mcontext codecs
// ---------------------------------------------------------------------------

/// Offset of `sigcontext` (`mcontext`) inside the Linux LP64 `rt_sigframe`
/// (128-byte `siginfo_t` + 176-byte `ucontext_t` prefix).
pub const SIGFRAME_MCONTEXT_OFFSET: usize = 128 + 176;

pub const RV64_MINSIGSTKSZ: usize = 2048;
pub const RV64_MCONTEXT_SIZE: usize = 32 * 8 + 528;
pub const RV64_FRAME_SIZE: usize = SIGFRAME_MCONTEXT_OFFSET + RV64_MCONTEXT_SIZE;
pub const RV64_SIGRETURN_TRAMPOLINE: [u8; 12] = [
    0x93, 0x08, 0xb0, 0x08, // li a7, 139
    0x73, 0x00, 0x00, 0x00, // ecall
    0x6f, 0x00, 0x00, 0x00, // j .
];

pub const LA64_MINSIGSTKSZ: usize = 4096;
pub const LA64_FP_EXT_OFFSET: usize = 272;
pub const LA64_MCONTEXT_SIZE: usize = LA64_FP_EXT_OFFSET + 288 + 16;
pub const LA64_FRAME_SIZE: usize = SIGFRAME_MCONTEXT_OFFSET + LA64_MCONTEXT_SIZE;
pub const LA64_FPU_CTX_HEADER: usize = 0x46505501 | (288 << 32);
pub const LA64_SIGRETURN_TRAMPOLINE: [u8; 12] = [
    0x0b, 0x2c, 0x82, 0x02, // addi.w a7, zero, 139
    0x00, 0x00, 0x2b, 0x00, // syscall 0
    0x00, 0x00, 0x00, 0x50, // b .
];

#[inline]
fn read_word(bytes: &[u8], offset: usize) -> usize {
    let mut raw = [0u8; core::mem::size_of::<usize>()];
    raw.copy_from_slice(&bytes[offset..offset + core::mem::size_of::<usize>()]);
    usize::from_ne_bytes(raw)
}

#[inline]
fn write_word(bytes: &mut [u8], offset: usize, value: usize) {
    bytes[offset..offset + core::mem::size_of::<usize>()].copy_from_slice(&value.to_ne_bytes());
}

pub fn rv64_encode_mcontext(pc: usize, x: &[usize; 32], f: &[usize; 32], fcsr: usize, dst: &mut [u8]) {
    assert!(dst.len() >= RV64_MCONTEXT_SIZE);
    write_word(dst, 0, pc);
    for i in 1..32 {
        write_word(dst, i * 8, x[i]);
    }
    for (i, &register) in f.iter().enumerate() {
        write_word(dst, (32 + i) * 8, register);
    }
    let offset = 64 * 8;
    dst[offset..offset + 4].copy_from_slice(&(fcsr as u32).to_ne_bytes());
}

pub fn rv64_decode_mcontext(
    src: &[u8],
    pc: &mut usize,
    x: &mut [usize; 32],
    f: &mut [usize; 32],
    fcsr: &mut usize,
) -> SysResult<()> {
    if src.len() < RV64_MCONTEXT_SIZE {
        return Err(Errno::EINVAL);
    }
    *pc = read_word(src, 0);
    for i in 1..32 {
        x[i] = read_word(src, i * 8);
    }
    for (i, register) in f.iter_mut().enumerate() {
        *register = read_word(src, (32 + i) * 8);
    }
    let offset = 64 * 8;
    *fcsr = u32::from_ne_bytes(src[offset..offset + 4].try_into().unwrap()) as usize & 0xff;
    Ok(())
}

pub fn la64_encode_mcontext(
    pc: usize,
    x: &[usize; 32],
    f: &[usize; 32],
    fcc: usize,
    fcsr: usize,
    dst: &mut [u8],
) {
    assert!(dst.len() >= LA64_MCONTEXT_SIZE);
    write_word(dst, 0, pc);
    for i in 1..32 {
        write_word(dst, (i + 1) * 8, x[i]);
    }
    write_word(dst, 33 * 8, 1); // SC_USED_FP
    write_word(dst, LA64_FP_EXT_OFFSET, LA64_FPU_CTX_HEADER);
    for (i, &register) in f.iter().enumerate() {
        write_word(dst, LA64_FP_EXT_OFFSET + 16 + i * 8, register);
    }
    write_word(dst, LA64_FP_EXT_OFFSET + 272, fcc);
    write_word(dst, LA64_FP_EXT_OFFSET + 280, fcsr);
    // Trailing 16 zeroed bytes terminate the LoongArch extcontext list.
}

pub fn la64_decode_mcontext(
    src: &[u8],
    pc: &mut usize,
    x: &mut [usize; 32],
    f: &mut [usize; 32],
    fcc: &mut usize,
    fcsr: &mut usize,
) -> SysResult<()> {
    if src.len() < LA64_MCONTEXT_SIZE {
        return Err(Errno::EINVAL);
    }
    if read_word(src, LA64_FP_EXT_OFFSET) != LA64_FPU_CTX_HEADER {
        return Err(Errno::EINVAL);
    }
    *pc = read_word(src, 0);
    for i in 1..32 {
        x[i] = read_word(src, (i + 1) * 8);
    }
    for i in 0..32 {
        f[i] = read_word(src, LA64_FP_EXT_OFFSET + 16 + i * 8);
    }
    *fcc = read_word(src, LA64_FP_EXT_OFFSET + 272) & 0xff;
    *fcsr = read_word(src, LA64_FP_EXT_OFFSET + 280) as u32 as usize;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hx_mm_types::{GenericPageTable, PageTableMemory, VirtPageNum, PTE_PER_PAGE};

    #[derive(Default)]
    struct TableMemory(Vec<[RawPte; PTE_PER_PAGE]>);

    impl PageTableMemory for TableMemory {
        fn table_ref(&self, ppn: PhysPageNum) -> &[RawPte; PTE_PER_PAGE] {
            &self.0[ppn.0 - 1]
        }

        fn table_mut(&mut self, ppn: PhysPageNum) -> &mut [RawPte; PTE_PER_PAGE] {
            &mut self.0[ppn.0 - 1]
        }

        fn alloc_table(&mut self) -> Option<PhysPageNum> {
            self.0.push([RawPte::empty(); PTE_PER_PAGE]);
            Some(PhysPageNum(self.0.len()))
        }

        fn free_unpublished_table(&mut self, ppn: PhysPageNum) {
            assert_eq!(ppn.0, self.0.len());
            self.0.pop();
        }
    }

    fn check_prepared_page_table<C: PteCodec>(writable_flags: PteFlags) {
        let mut mem = TableMemory::default();
        let root = mem.alloc_table().unwrap();
        let mut table = GenericPageTable::<C, _>::new(root, mem);
        let vpn = VirtPageNum(0x10_001);
        let adjacent = VirtPageNum(0x10_002);
        let first = PhysPageNum(0x80200);
        let replacement = PhysPageNum(0x80234);

        table.prepare_mapping(vpn).unwrap();
        assert_eq!(table.translate(vpn), None);
        table.install_prepared(vpn, first, PteFlags::R).unwrap();
        assert_eq!(table.translate(vpn).unwrap().0, first);
        assert_eq!(table.translate(adjacent), None);
        table
            .install_prepared(vpn, replacement, PteFlags::R | PteFlags::W | PteFlags::U)
            .unwrap();
        assert_eq!(table.translate(vpn), Some((replacement, writable_flags)));
        assert_eq!(table.translate(adjacent), None);
        let retired = table.unmap_and_reclaim(vpn).unwrap();
        assert_eq!(
            retired.iter().collect::<Vec<_>>(),
            [PhysPageNum(3), PhysPageNum(2)]
        );
        assert_eq!(table.translate(vpn), None);
    }

    #[test]
    fn generic_page_table_with_real_codecs() {
        let writable = PteFlags::V | PteFlags::R | PteFlags::W | PteFlags::U;
        check_prepared_page_table::<Rv64PteCodec<false>>(writable);
        check_prepared_page_table::<Rv64PteCodec<true>>(writable | PteFlags::A | PteFlags::D);
        check_prepared_page_table::<La64PteCodec>(writable);
    }

    #[test]
    fn rv64_pte_roundtrip_and_smp_ad_bits() {
        let ppn = PhysPageNum(0x80234);
        let flags = PteFlags::V | PteFlags::R | PteFlags::W | PteFlags::U;

        let raw_up = rv64_encode_pte(ppn.0, flags, false);
        assert_eq!(rv64_decode_pte(raw_up), (ppn, flags));

        let raw_smp = rv64_encode_pte(ppn.0, flags, true);
        let (dec_ppn, dec_flags) = rv64_decode_pte(raw_smp);
        assert_eq!(dec_ppn, ppn);
        assert!(dec_flags.contains(flags | PteFlags::A | PteFlags::D));

        // Read-only leaf sets A but not D under SMP.
        let ro_smp = rv64_encode_pte(ppn.0, PteFlags::V | PteFlags::R | PteFlags::U, true);
        let (_, ro_flags) = rv64_decode_pte(ro_smp);
        assert!(ro_flags.contains(PteFlags::A));
        assert!(!ro_flags.contains(PteFlags::D));

        let dir = rv64_encode_dir(ppn.0);
        assert_eq!(rv64_decode_pte(dir), (ppn, PteFlags::V));

        assert_eq!(rv64_token_to_root(rv64_root_to_token(ppn.0)), ppn.0);
    }

    #[test]
    fn la64_pte_roundtrip_and_directory() {
        let ppn = PhysPageNum(0x12345);
        let flags = PteFlags::V | PteFlags::R | PteFlags::W | PteFlags::X | PteFlags::U;
        let raw = la64_encode_pte(ppn.0, flags);
        assert_eq!(la64_decode_pte(raw), (ppn, flags));

        let ro = PteFlags::V | PteFlags::R | PteFlags::U;
        let raw_ro = la64_encode_pte(ppn.0, ro);
        assert_eq!(la64_decode_pte(raw_ro), (ppn, ro));

        let dir = la64_encode_dir(ppn.0);
        assert_eq!(la64_decode_pte(dir), (ppn, PteFlags::V));
        assert_eq!(la64_decode_pte(0), (PhysPageNum(0), PteFlags::empty()));
        assert_eq!(la64_token_to_root(la64_root_to_token(ppn.0)), ppn.0);
    }

    #[test]
    fn signal_mcontext_roundtrip_rv64_and_la64() {
        let mut gprs = [0usize; 32];
        for i in 1..32 {
            gprs[i] = 0x1000 + i;
        }
        let mut fprs = [0usize; 32];
        for i in 0..32 {
            fprs[i] = 0x2000 + i;
        }
        let mut rv_buf = [0u8; RV64_MCONTEXT_SIZE];
        rv64_encode_mcontext(0xdead_beef, &gprs, &fprs, 0x31, &mut rv_buf);
        let mut rv_pc = 0;
        let mut rv_x = [0usize; 32];
        let mut rv_f = [0usize; 32];
        let mut rv_fcsr = 0;
        rv64_decode_mcontext(&rv_buf, &mut rv_pc, &mut rv_x, &mut rv_f, &mut rv_fcsr).unwrap();
        assert_eq!(rv_pc, 0xdead_beef);
        assert_eq!(rv_x, gprs);
        assert_eq!(rv_f, fprs);
        assert_eq!(rv_fcsr, 0x31);

        let mut la_buf = [0u8; LA64_MCONTEXT_SIZE];
        la64_encode_mcontext(0xcafe_babe, &gprs, &fprs, 0x5a, 0x1234_5678, &mut la_buf);
        let mut la_pc = 0;
        let mut la_x = [0usize; 32];
        let mut la_f = [0usize; 32];
        let mut la_fcc = 0;
        let mut la_fcsr = 0;
        la64_decode_mcontext(
            &la_buf,
            &mut la_pc,
            &mut la_x,
            &mut la_f,
            &mut la_fcc,
            &mut la_fcsr,
        )
        .unwrap();
        assert_eq!(la_pc, 0xcafe_babe);
        assert_eq!(la_x, gprs);
        assert_eq!(la_f, fprs);
        assert_eq!(la_fcc, 0x5a);
        assert_eq!(la_fcsr, 0x1234_5678);

        // Corrupt FPU magic header must be rejected without mutating state.
        la_buf[LA64_FP_EXT_OFFSET] ^= 0xff;
        assert_eq!(
            la64_decode_mcontext(
                &la_buf,
                &mut la_pc,
                &mut la_x,
                &mut la_f,
                &mut la_fcc,
                &mut la_fcsr,
            ),
            Err(Errno::EINVAL)
        );
    }
}
