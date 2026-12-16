use crate::{
    PhysAddr, PhysPageNum, PteCodec, PteFlags, RawPte, VirtAddr, VirtPageNum, PTE_PER_PAGE,
};
use core::marker::PhantomData;

/// Error returned by [`GenericPageTable`] mutation operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapError {
    /// Backing allocator ran out of page-table frames.
    OutOfMemory,
    /// Target VPN is already mapped.
    AlreadyMapped,
    /// Target VPN is not currently mapped.
    NotMapped,
}

/// Non-root page-table frames unlinked by [`GenericPageTable::unmap_and_reclaim`].
///
/// The caller owns releasing these frames after executing any required TLB shootdown.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReclaimedTables {
    frames: [Option<PhysPageNum>; 2],
    count: usize,
}

impl ReclaimedTables {
    #[inline]
    fn push(&mut self, ppn: PhysPageNum) {
        self.frames[self.count] = Some(ppn);
        self.count += 1;
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    #[inline]
    pub fn as_slice(&self) -> &[Option<PhysPageNum>] {
        &self.frames[..self.count]
    }

    pub fn iter(&self) -> impl Iterator<Item = PhysPageNum> + '_ {
        self.as_slice().iter().copied().flatten()
    }
}

/// Safe memory accessor for 3-level page-table traversal and manipulation.
///
/// Implementations map a table's [`PhysPageNum`] into a 512-entry slice (either via
/// kernel direct-map memory or an in-memory map during host unit tests).
pub trait PageTableMemory {
    /// Read-only view of the 512 PTE slots in table `ppn`.
    fn table_ref(&self, ppn: PhysPageNum) -> &[RawPte; PTE_PER_PAGE];
    /// Mutable view of the 512 PTE slots in table `ppn`.
    fn table_mut(&mut self, ppn: PhysPageNum) -> &mut [RawPte; PTE_PER_PAGE];
    /// Allocate a zero-initialized page-table frame.
    fn alloc_table(&mut self) -> Option<PhysPageNum>;
    /// Roll back a freshly allocated table frame that was never published.
    fn free_unpublished_table(&mut self, ppn: PhysPageNum);
    /// Publish a directory pointer into a parent slot (may emit a Release barrier on SMP).
    #[inline]
    fn publish_dir(&mut self, parent: PhysPageNum, index: usize, entry: RawPte) {
        self.table_mut(parent)[index] = entry;
    }
}

/// Architecture-independent 3-level (9+9+9) page-table walker and mutator.
pub struct GenericPageTable<C: PteCodec, M: PageTableMemory> {
    root_ppn: PhysPageNum,
    memory: M,
    _codec: PhantomData<C>,
}

impl<C: PteCodec, M: PageTableMemory> GenericPageTable<C, M> {
    pub fn new(root_ppn: PhysPageNum, memory: M) -> Self {
        Self {
            root_ppn,
            memory,
            _codec: PhantomData,
        }
    }

    #[inline]
    pub fn root_ppn(&self) -> PhysPageNum {
        self.root_ppn
    }

    #[inline]
    pub fn memory(&self) -> &M {
        &self.memory
    }

    #[inline]
    pub fn memory_mut(&mut self) -> &mut M {
        &mut self.memory
    }

    /// Look up the leaf PTE for `vpn`, returning `None` for an unmapped page.
    pub fn translate(&self, vpn: VirtPageNum) -> Option<(PhysPageNum, PteFlags)> {
        let leaf_table = self.find_leaf_table(vpn)?;
        let leaf_raw = self.memory.table_ref(leaf_table)[vpn.indexes()[2]];
        let (ppn, flags) = C::decode(leaf_raw);
        if !flags.contains(PteFlags::V) {
            return None;
        }
        Some((ppn, flags))
    }

    /// Translate a virtual byte address into its mapped physical byte address.
    pub fn translate_va(&self, va: VirtAddr) -> Option<PhysAddr> {
        let (ppn, _) = self.translate(va.floor())?;
        let base = PhysAddr::from(ppn).as_usize();
        Some(PhysAddr(base + va.page_offset()))
    }

    /// Map `vpn` to `ppn` with `flags`, allocating intermediate tables atomically on OOM.
    pub fn map(
        &mut self,
        vpn: VirtPageNum,
        ppn: PhysPageNum,
        flags: PteFlags,
    ) -> Result<(), MapError> {
        let leaf_table = self.ensure_leaf_table(vpn)?;
        let leaf_idx = vpn.indexes()[2];
        let existing = self.memory.table_ref(leaf_table)[leaf_idx];
        if C::is_valid(existing) {
            return Err(MapError::AlreadyMapped);
        }
        self.memory.table_mut(leaf_table)[leaf_idx] = C::encode_leaf(ppn, flags | PteFlags::V);
        Ok(())
    }

    /// Allocate the directory path without changing an existing leaf mapping.
    pub fn prepare_mapping(&mut self, vpn: VirtPageNum) -> Result<(), MapError> {
        self.ensure_leaf_table(vpn).map(|_| ())
    }

    /// Write the leaf in an already prepared path, replacing any existing mapping.
    pub fn install_prepared(
        &mut self,
        vpn: VirtPageNum,
        ppn: PhysPageNum,
        flags: PteFlags,
    ) -> Result<(), MapError> {
        let leaf_table = self.find_leaf_table(vpn).ok_or(MapError::NotMapped)?;
        self.memory.table_mut(leaf_table)[vpn.indexes()[2]] =
            C::encode_leaf(ppn, flags | PteFlags::V);
        Ok(())
    }

    /// Update an existing mapping's physical frame and flags.
    pub fn remap(
        &mut self,
        vpn: VirtPageNum,
        ppn: PhysPageNum,
        flags: PteFlags,
    ) -> Result<(), MapError> {
        let leaf_table = self.find_leaf_table(vpn).ok_or(MapError::NotMapped)?;
        let leaf_idx = vpn.indexes()[2];
        if !C::is_valid(self.memory.table_ref(leaf_table)[leaf_idx]) {
            return Err(MapError::NotMapped);
        }
        self.memory.table_mut(leaf_table)[leaf_idx] = C::encode_leaf(ppn, flags | PteFlags::V);
        Ok(())
    }

    /// Change the permission flags of an existing valid leaf mapping while preserving PPN.
    pub fn set_flags(&mut self, vpn: VirtPageNum, flags: PteFlags) -> Result<(), MapError> {
        let leaf_table = self.find_leaf_table(vpn).ok_or(MapError::NotMapped)?;
        let leaf_idx = vpn.indexes()[2];
        let (ppn, old_flags) = C::decode(self.memory.table_ref(leaf_table)[leaf_idx]);
        if !old_flags.contains(PteFlags::V) {
            return Err(MapError::NotMapped);
        }
        self.memory.table_mut(leaf_table)[leaf_idx] = C::encode_leaf(ppn, flags | PteFlags::V);
        Ok(())
    }

    /// Unmap `vpn` without reclaiming intermediate directory pages.
    pub fn unmap(&mut self, vpn: VirtPageNum) -> Result<(), MapError> {
        let leaf_table = self.find_leaf_table(vpn).ok_or(MapError::NotMapped)?;
        let leaf_idx = vpn.indexes()[2];
        if !C::is_valid(self.memory.table_ref(leaf_table)[leaf_idx]) {
            return Err(MapError::NotMapped);
        }
        self.memory.table_mut(leaf_table)[leaf_idx] = RawPte::empty();
        Ok(())
    }

    /// Unmap `vpn` and unlink any newly empty non-root leaf/middle page tables.
    pub fn unmap_and_reclaim(&mut self, vpn: VirtPageNum) -> Result<ReclaimedTables, MapError> {
        self.unmap(vpn)?;
        Ok(self.reclaim_empty_path(vpn))
    }

    /// Unlink any empty non-root page tables along the walk path for `vpn`.
    pub fn reclaim_empty_path(&mut self, vpn: VirtPageNum) -> ReclaimedTables {
        let mut reclaimed = ReclaimedTables::default();
        let [top, mid, _] = vpn.indexes();
        let (mid_ppn, top_flags) = C::decode(self.memory.table_ref(self.root_ppn)[top]);
        if !top_flags.contains(PteFlags::V) {
            return reclaimed;
        }
        let (leaf_ppn, mid_flags) = C::decode(self.memory.table_ref(mid_ppn)[mid]);
        if !mid_flags.contains(PteFlags::V) {
            return reclaimed;
        }
        let levels = [(mid_ppn, mid, leaf_ppn), (self.root_ppn, top, mid_ppn)];
        for (parent, idx, child) in levels {
            if self
                .memory
                .table_ref(child)
                .iter()
                .any(|&raw| C::is_valid(raw))
            {
                break;
            }
            self.memory.table_mut(parent)[idx] = RawPte::empty();
            reclaimed.push(child);
        }
        reclaimed
    }

    fn find_leaf_table(&self, vpn: VirtPageNum) -> Option<PhysPageNum> {
        let [top, mid, _] = vpn.indexes();
        let (mid_ppn, top_flags) = C::decode(self.memory.table_ref(self.root_ppn)[top]);
        if !top_flags.contains(PteFlags::V) {
            return None;
        }
        let (leaf_ppn, mid_flags) = C::decode(self.memory.table_ref(mid_ppn)[mid]);
        if !mid_flags.contains(PteFlags::V) {
            return None;
        }
        Some(leaf_ppn)
    }

    fn ensure_leaf_table(&mut self, vpn: VirtPageNum) -> Result<PhysPageNum, MapError> {
        let [top, mid, _] = vpn.indexes();
        let (mid_ppn, top_flags) = C::decode(self.memory.table_ref(self.root_ppn)[top]);
        if !top_flags.contains(PteFlags::V) {
            // Allocate both levels before publishing so an OOM leaves no dangling table.
            let new_mid = self.memory.alloc_table().ok_or(MapError::OutOfMemory)?;
            let new_leaf = match self.memory.alloc_table() {
                Some(ppn) => ppn,
                None => {
                    self.memory.free_unpublished_table(new_mid);
                    return Err(MapError::OutOfMemory);
                }
            };
            self.memory.table_mut(new_mid)[mid] = C::encode_dir(new_leaf);
            self.memory
                .publish_dir(self.root_ppn, top, C::encode_dir(new_mid));
            return Ok(new_leaf);
        }

        let (leaf_ppn, mid_flags) = C::decode(self.memory.table_ref(mid_ppn)[mid]);
        if !mid_flags.contains(PteFlags::V) {
            let new_leaf = self.memory.alloc_table().ok_or(MapError::OutOfMemory)?;
            self.memory
                .publish_dir(mid_ppn, mid, C::encode_dir(new_leaf));
            return Ok(new_leaf);
        }
        Ok(leaf_ppn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    struct Sv39MockCodec;

    impl PteCodec for Sv39MockCodec {
        fn encode_leaf(ppn: PhysPageNum, flags: PteFlags) -> RawPte {
            RawPte((ppn.0 << 10) | usize::from(flags.bits()))
        }

        fn encode_dir(ppn: PhysPageNum) -> RawPte {
            RawPte((ppn.0 << 10) | usize::from(PteFlags::V.bits()))
        }

        fn decode(raw: RawPte) -> (PhysPageNum, PteFlags) {
            let ppn = PhysPageNum((raw.0 >> 10) & ((1usize << 44) - 1));
            let flags = PteFlags::from_bits_truncate(raw.0 as u8);
            (ppn, flags)
        }
    }

    struct MockMem {
        tables: BTreeMap<PhysPageNum, [RawPte; PTE_PER_PAGE]>,
        next_ppn: usize,
        budget: usize,
        freed: usize,
    }

    impl MockMem {
        fn new(budget: usize) -> (Self, PhysPageNum) {
            let mut mem = Self {
                tables: BTreeMap::new(),
                next_ppn: 1,
                budget,
                freed: 0,
            };
            let root = mem.alloc_table().expect("root table");
            (mem, root)
        }
    }

    impl PageTableMemory for MockMem {
        fn table_ref(&self, ppn: PhysPageNum) -> &[RawPte; PTE_PER_PAGE] {
            self.tables.get(&ppn).expect("valid table ppn")
        }

        fn table_mut(&mut self, ppn: PhysPageNum) -> &mut [RawPte; PTE_PER_PAGE] {
            self.tables.get_mut(&ppn).expect("valid table ppn")
        }

        fn alloc_table(&mut self) -> Option<PhysPageNum> {
            if self.budget == 0 {
                return None;
            }
            self.budget -= 1;
            let ppn = PhysPageNum(self.next_ppn);
            self.next_ppn += 1;
            self.tables.insert(ppn, [RawPte::empty(); PTE_PER_PAGE]);
            Some(ppn)
        }

        fn free_unpublished_table(&mut self, ppn: PhysPageNum) {
            self.tables.remove(&ppn).expect("allocated table");
            self.budget += 1;
            self.freed += 1;
        }
    }

    #[test]
    fn map_translate_remap_set_flags_and_reclaim() {
        let (mem, root) = MockMem::new(16);
        let mut pt = GenericPageTable::<Sv39MockCodec, _>::new(root, mem);

        let vpn1 = VirtPageNum(0x10_005);
        let vpn2 = VirtPageNum(0x10_006);
        let ppn1 = PhysPageNum(0x80200);
        let ppn2 = PhysPageNum(0x80201);

        pt.map(vpn1, ppn1, PteFlags::R | PteFlags::W | PteFlags::U)
            .unwrap();
        assert_eq!(
            pt.map(vpn1, ppn2, PteFlags::R),
            Err(MapError::AlreadyMapped)
        );
        pt.map(vpn2, ppn2, PteFlags::R | PteFlags::X | PteFlags::U)
            .unwrap();

        let (got_ppn, got_flags) = pt.translate(vpn1).unwrap();
        assert_eq!(got_ppn, ppn1);
        assert_eq!(
            got_flags,
            PteFlags::V | PteFlags::R | PteFlags::W | PteFlags::U
        );

        let va = VirtAddr::from((vpn1.0 << 12) + 0x345);
        assert_eq!(pt.translate_va(va), Some(PhysAddr((ppn1.0 << 12) + 0x345)));

        // set_flags preserves PPN.
        pt.set_flags(vpn1, PteFlags::R | PteFlags::U).unwrap();
        let (got_ppn, got_flags) = pt.translate(vpn1).unwrap();
        assert_eq!(got_ppn, ppn1);
        assert!(!got_flags.contains(PteFlags::W));

        // remap changes PPN and flags.
        pt.remap(vpn1, PhysPageNum(0x80300), PteFlags::R | PteFlags::W)
            .unwrap();
        assert_eq!(pt.translate(vpn1).unwrap().0, PhysPageNum(0x80300));

        // Unmapping first page leaves sibling intact -> 0 tables reclaimed.
        let r1 = pt.unmap_and_reclaim(vpn1).unwrap();
        assert!(r1.is_empty());
        assert!(pt.translate(vpn1).is_none());
        assert!(pt.translate(vpn2).is_some());

        // Unmapping last page reclaims both leaf and middle directory tables.
        let r2 = pt.unmap_and_reclaim(vpn2).unwrap();
        assert_eq!(r2.len(), 2);
        assert!(pt.translate(vpn2).is_none());
        assert_eq!(pt.unmap(vpn2), Err(MapError::NotMapped));
    }

    #[test]
    fn deferred_reclaim_unlinks_each_empty_table_once() {
        let (mem, root) = MockMem::new(4);
        let mut pt = GenericPageTable::<Sv39MockCodec, _>::new(root, mem);
        let first = VirtPageNum(0);
        let last = VirtPageNum(PTE_PER_PAGE - 1);
        let next = VirtPageNum(PTE_PER_PAGE);
        for vpn in [first, last, next] {
            pt.map(vpn, PhysPageNum(0x90000), PteFlags::R).unwrap();
        }

        pt.unmap(first).unwrap();
        assert!(pt.reclaim_empty_path(first).is_empty());
        pt.unmap(last).unwrap();
        assert_eq!(pt.reclaim_empty_path(last).len(), 1);
        assert!(pt.reclaim_empty_path(last).is_empty());
        assert!(pt.translate(next).is_some());
        pt.unmap(next).unwrap();
        assert_eq!(pt.reclaim_empty_path(next).len(), 2);
        assert!(pt.reclaim_empty_path(next).is_empty());
    }

    #[test]
    fn oom_during_branch_allocation_rolls_back_cleanly() {
        // Budget = 2: 1 for root, 1 for middle, 0 left for leaf -> must roll back middle.
        let (mem, root) = MockMem::new(2);
        let mut pt = GenericPageTable::<Sv39MockCodec, _>::new(root, mem);

        let vpn = VirtPageNum(0x20_001);
        assert_eq!(
            pt.map(vpn, PhysPageNum(0x90000), PteFlags::R),
            Err(MapError::OutOfMemory)
        );
        assert_eq!(pt.memory().freed, 1);
        assert_eq!(pt.memory().budget, 1);
        assert!(pt.translate(vpn).is_none());
    }
}
