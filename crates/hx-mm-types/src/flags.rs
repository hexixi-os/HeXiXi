use crate::PhysPageNum;
use bitflags::bitflags;

bitflags! {
    /// Architecture-independent software page-table entry flags.
    ///
    /// Architectures translate these canonical flags to and from their hardware PTE
    /// bit layout in `hx-arch::ArchMmu`.
    pub struct PteFlags: u8 {
        const V = 1 << 0;
        const R = 1 << 1;
        const W = 1 << 2;
        const X = 1 << 3;
        const U = 1 << 4;
        const G = 1 << 5;
        const A = 1 << 6;
        const D = 1 << 7;
    }
}

/// Compatibility alias matching existing kernel naming.
pub type PTEFlags = PteFlags;

bitflags! {
    /// Virtual memory area mapping permissions.
    pub struct MapPerm: u8 {
        const R = 1 << 1;
        const W = 1 << 2;
        const X = 1 << 3;
        const U = 1 << 4;
    }
}

/// Compatibility alias matching existing kernel naming.
pub type MapPermission = MapPerm;

impl MapPerm {
    #[inline]
    pub const fn to_pte_flags(self) -> PteFlags {
        PteFlags::from_bits_truncate(self.bits())
    }
}

impl From<MapPerm> for PteFlags {
    #[inline]
    fn from(perm: MapPerm) -> Self {
        perm.to_pte_flags()
    }
}

/// Architecture-opaque 64-bit raw hardware page-table entry word.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RawPte(pub usize);

impl RawPte {
    #[inline]
    pub const fn empty() -> Self {
        Self(0)
    }

    #[inline]
    pub const fn bits(self) -> usize {
        self.0
    }
}

/// Architecture-specific PTE encoder/decoder contract used by generic table walkers.
pub trait PteCodec {
    /// Encode a leaf mapping entry with physical page number and canonical flags.
    fn encode_leaf(ppn: PhysPageNum, flags: PteFlags) -> RawPte;
    /// Encode an intermediate directory entry pointing to a child page table.
    fn encode_dir(ppn: PhysPageNum) -> RawPte;
    /// Decode a raw entry back into `(ppn, flags)`.
    fn decode(raw: RawPte) -> (PhysPageNum, PteFlags);

    #[inline]
    fn is_valid(raw: RawPte) -> bool {
        Self::decode(raw).1.contains(PteFlags::V)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_perm_matches_pte_flag_positions() {
        let perm = MapPermission::R | MapPermission::W | MapPermission::U;
        let flags: PteFlags = perm.into();
        assert_eq!(flags, PteFlags::R | PteFlags::W | PteFlags::U);
        assert!(!flags.contains(PteFlags::X));
        assert!(!flags.contains(PteFlags::V));
    }
}
