use core::fmt::{self, Debug, Formatter};

/// Architectural base page size (4 KiB), shared across RV64 Sv39 and LA64 3-level tables.
pub const PAGE_SIZE: usize = 0x1000;
/// Number of low offset bits in a 4 KiB page.
pub const PAGE_SIZE_BITS: usize = 12;
/// Number of page-table levels in the canonical 39-bit virtual address space.
pub const PAGE_TABLE_LEVELS: usize = 3;
/// Number of 64-bit PTE slots per 4 KiB page table.
pub const PTE_PER_PAGE: usize = PAGE_SIZE / core::mem::size_of::<usize>();

/// Canonical virtual address width (three 9-bit table levels + 12-bit offset).
pub const VA_BITS: usize = 39;
/// Virtual page number bit width.
pub const VPN_BITS: usize = VA_BITS - PAGE_SIZE_BITS;
/// Maximum physical address width across supported 64-bit targets (Sv39 supports 56-bit PA).
pub const PA_BITS_MAX: usize = 56;
/// Maximum physical page number bit width.
pub const PPN_BITS_MAX: usize = PA_BITS_MAX - PAGE_SIZE_BITS;

/// Physical byte address.
#[repr(C)]
#[derive(Copy, Clone, Ord, PartialOrd, Eq, PartialEq, Hash, Default)]
pub struct PhysAddr(pub usize);

/// Virtual byte address.
#[repr(C)]
#[derive(Copy, Clone, Ord, PartialOrd, Eq, PartialEq, Hash, Default)]
pub struct VirtAddr(pub usize);

/// 4 KiB physical page frame number.
#[repr(C)]
#[derive(Copy, Clone, Ord, PartialOrd, Eq, PartialEq, Hash, Default)]
pub struct PhysPageNum(pub usize);

/// 4 KiB virtual page number.
#[repr(C)]
#[derive(Copy, Clone, Ord, PartialOrd, Eq, PartialEq, Hash, Default)]
pub struct VirtPageNum(pub usize);

impl Debug for VirtAddr {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_fmt(format_args!("VA:{:#x}", self.0))
    }
}

impl Debug for VirtPageNum {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_fmt(format_args!("VPN:{:#x}", self.0))
    }
}

impl Debug for PhysAddr {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_fmt(format_args!("PA:{:#x}", self.0))
    }
}

impl Debug for PhysPageNum {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_fmt(format_args!("PPN:{:#x}", self.0))
    }
}

impl From<usize> for PhysAddr {
    #[inline]
    fn from(v: usize) -> Self {
        Self(v & ((1usize << PA_BITS_MAX) - 1))
    }
}

impl From<usize> for PhysPageNum {
    #[inline]
    fn from(v: usize) -> Self {
        Self(v & ((1usize << PPN_BITS_MAX) - 1))
    }
}

impl From<usize> for VirtAddr {
    #[inline]
    fn from(v: usize) -> Self {
        Self(v & ((1usize << VA_BITS) - 1))
    }
}

impl From<usize> for VirtPageNum {
    #[inline]
    fn from(v: usize) -> Self {
        Self(v & ((1usize << VPN_BITS) - 1))
    }
}

impl From<PhysAddr> for usize {
    #[inline]
    fn from(v: PhysAddr) -> Self {
        v.0
    }
}

impl From<PhysPageNum> for usize {
    #[inline]
    fn from(v: PhysPageNum) -> Self {
        v.0
    }
}

impl From<VirtAddr> for usize {
    #[inline]
    fn from(v: VirtAddr) -> Self {
        if v.0 >= (1usize << (VA_BITS - 1)) {
            v.0 | (!((1usize << VA_BITS) - 1))
        } else {
            v.0
        }
    }
}

impl From<VirtPageNum> for usize {
    #[inline]
    fn from(v: VirtPageNum) -> Self {
        v.0
    }
}

impl VirtAddr {
    /// Construct a raw virtual address without masking high direct-map bits.
    #[inline]
    pub const fn new_raw(raw: usize) -> Self {
        Self(raw)
    }

    /// Return the stored raw `usize` without canonical sign-extension.
    #[inline]
    pub const fn as_raw(self) -> usize {
        self.0
    }

    #[inline]
    pub const fn floor(&self) -> VirtPageNum {
        VirtPageNum(self.0 / PAGE_SIZE)
    }

    #[inline]
    pub const fn ceil(&self) -> VirtPageNum {
        VirtPageNum(self.0.saturating_add(PAGE_SIZE - 1) / PAGE_SIZE)
    }

    #[inline]
    pub const fn page_offset(&self) -> usize {
        self.0 & (PAGE_SIZE - 1)
    }

    #[inline]
    pub const fn aligned(&self) -> bool {
        self.page_offset() == 0
    }
}

impl From<VirtAddr> for VirtPageNum {
    #[inline]
    fn from(v: VirtAddr) -> Self {
        assert_eq!(v.page_offset(), 0);
        v.floor()
    }
}

impl From<VirtPageNum> for VirtAddr {
    #[inline]
    fn from(v: VirtPageNum) -> Self {
        Self(v.0 << PAGE_SIZE_BITS)
    }
}

impl PhysAddr {
    /// Mask `v` to a specific architecture physical address width (`pa_bits`).
    #[inline]
    pub const fn from_masked(v: usize, pa_bits: usize) -> Self {
        if pa_bits >= usize::BITS as usize {
            Self(v)
        } else {
            Self(v & ((1usize << pa_bits) - 1))
        }
    }

    #[inline]
    pub const fn as_usize(self) -> usize {
        self.0
    }

    #[inline]
    pub const fn is_null(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn floor(&self) -> PhysPageNum {
        PhysPageNum(self.0 / PAGE_SIZE)
    }

    #[inline]
    pub const fn ceil(&self) -> PhysPageNum {
        PhysPageNum(self.0.saturating_add(PAGE_SIZE - 1) / PAGE_SIZE)
    }

    #[inline]
    pub const fn page_offset(&self) -> usize {
        self.0 & (PAGE_SIZE - 1)
    }

    #[inline]
    pub const fn aligned(&self) -> bool {
        self.page_offset() == 0
    }
}

impl From<PhysAddr> for PhysPageNum {
    #[inline]
    fn from(v: PhysAddr) -> Self {
        assert_eq!(v.page_offset(), 0);
        v.floor()
    }
}

impl From<PhysPageNum> for PhysAddr {
    #[inline]
    fn from(v: PhysPageNum) -> Self {
        Self(v.0 << PAGE_SIZE_BITS)
    }
}

impl VirtPageNum {
    /// Decompose a 27-bit VPN into `[level2, level1, level0]` 9-bit page-table indexes.
    #[inline]
    pub const fn indexes(&self) -> [usize; PAGE_TABLE_LEVELS] {
        let mut vpn = self.0;
        let idx2 = vpn & 511;
        vpn >>= 9;
        let idx1 = vpn & 511;
        vpn >>= 9;
        let idx0 = vpn & 511;
        [idx0, idx1, idx2]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virt_addr_canonical_and_rounding() {
        assert_eq!(VirtAddr::from(0).floor(), VirtPageNum(0));
        assert_eq!(VirtAddr::from(0).ceil(), VirtPageNum(0));
        assert!(VirtAddr::from(0).aligned());

        let va = VirtAddr::from(0x1234_5678usize);
        assert_eq!(va.page_offset(), 0x678);
        assert!(!va.aligned());
        assert_eq!(va.floor(), VirtPageNum(0x12345));
        assert_eq!(va.ceil(), VirtPageNum(0x12346));

        // High canonical kernel address (e.g. TRAMPOLINE = usize::MAX - PAGE_SIZE + 1).
        let trampoline = usize::MAX - PAGE_SIZE + 1;
        let va_hi = VirtAddr::from(trampoline);
        assert_eq!(usize::from(va_hi), trampoline);
        let vpn_hi: VirtPageNum = va_hi.into();
        assert_eq!(vpn_hi.indexes(), [511, 511, 511]);
    }

    #[test]
    fn phys_addr_masking_and_conversion() {
        let pa = PhysAddr::from_masked(0x9000_0000_0020_1000usize, 48);
        assert_eq!(pa.as_usize(), 0x0020_1000);
        assert!(pa.aligned());
        let ppn: PhysPageNum = pa.into();
        assert_eq!(ppn, PhysPageNum(0x201));
        assert_eq!(PhysAddr::from(ppn), pa);

        let pa0 = PhysAddr::from(0);
        assert!(pa0.is_null());
        assert_eq!(pa0.ceil(), PhysPageNum(0));
        assert_eq!(PhysAddr::from(1).ceil(), PhysPageNum(1));
        assert_eq!(PhysAddr::from(PAGE_SIZE).ceil(), PhysPageNum(1));
        assert_eq!(PhysAddr::from(PAGE_SIZE + 1).ceil(), PhysPageNum(2));
    }

    #[test]
    fn vpn_indexes_decomposition() {
        let vpn = VirtPageNum((0x123 << 18) | (0x045 << 9) | 0x1ff);
        assert_eq!(vpn.indexes(), [0x123, 0x045, 0x1ff]);
    }
}
