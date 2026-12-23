use hx_abi::Errno;
use hx_abi::SysResult;
use super::elf::{ElfHeaders, ElfImage};
use super::resident::{alloc_page, ResidentPage};
use super::vma::{LockMode, PageFault, PreparedFault, VmaBacking, VmaSpace, USER_END};
use super::{FrameTracker, MapPermission, PTEFlags, PageTable};
use super::{PhysPageNum, PhysPageNumExt, StepByOne, VPNRange, VirtAddr, VirtPageNum};
use crate::arch::{ArchMmu, CurrentArch};
use crate::config::{PAGE_SIZE, USER_STACK_SIZE};
#[cfg(not(target_arch = "riscv64"))]
use crate::config::TRAMPOLINE;
use crate::fs::{open_dentry_executable, open_executable, resolve_path, Executable};
use crate::sync::IrqSpinLock;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;
use core::sync::atomic::{AtomicUsize, Ordering};
use lazy_static::*;

lazy_static! {
    pub static ref KERNEL_SPACE: Arc<IrqSpinLock<MemorySet>> =
        Arc::new(IrqSpinLock::new_leveled(MemorySet::new_kernel(), 2, "Kernel address space"));
}

pub fn kernel_token() -> usize {
    #[cfg(target_arch = "riscv64")]
    return PageTable::kernel_token();
    #[cfg(not(target_arch = "riscv64"))]
    KERNEL_SPACE.lock().token()
}

pub struct MemorySet {
    page_table: PageTable,
    areas: Vec<MapArea>,
    vmas: VmaSpace,
    // Invalidate unlocked population on replacement, protection changes or discarded pages.
    mapping_epoch: usize,
    pub(crate) future_lock: LockMode,
    tlb: AddressSpaceTlb,
}

#[derive(Default)]
pub(super) struct AddressSpaceTlb {
    // The scheduler keeps a handle so switch-out never needs the address-space lock.
    active_cpus: Arc<AtomicUsize>,
    shared_kernel: bool,
}

impl AddressSpaceTlb {
    pub(super) fn flush_page(&self, vpn: VirtPageNum) {
        let mask = self.active_cpus.load(Ordering::Acquire);
        crate::arch::flush_tlb_mask(mask, Some(vpn.into()));
    }
}

const TLB_BATCH_PAGES: usize = 16;

pub(super) struct TlbBatch {
    pages: [VirtPageNum; TLB_BATCH_PAGES],
    len: usize,
}

impl TlbBatch {
    pub(super) fn new() -> Self {
        Self {
            pages: [VirtPageNum(0); TLB_BATCH_PAGES],
            len: 0,
        }
    }

    pub(super) fn record(&mut self, vpn: VirtPageNum) {
        if self.len < TLB_BATCH_PAGES {
            self.pages[self.len] = vpn;
        }
        self.len = (self.len + 1).min(TLB_BATCH_PAGES + 1);
    }

    pub(super) fn flush(self, tlb: &AddressSpaceTlb, removed_tables: bool) {
        if self.len == 0 && !removed_tables {
            return;
        }
        if tlb.shared_kernel {
            crate::arch::flush_tlb();
            return;
        }
        let mask = tlb.active_cpus.load(Ordering::Acquire);
        if mask == 0 {
            return;
        }
        // RISC-V permits cached non-leaf PTEs. Unlinking a page-table page requires
        // an all-address fence before the old table frame can be reused.
        if removed_tables || self.len > TLB_BATCH_PAGES {
            crate::arch::flush_tlb_mask(mask, None);
        } else {
            for &vpn in &self.pages[..self.len] {
                crate::arch::flush_tlb_mask(mask, Some(vpn.into()));
            }
        }
    }
}

impl MemorySet {
    pub fn new_bare() -> Self {
        Self::try_new_bare().expect("out of page-table frames")
    }

    fn try_new_bare() -> Option<Self> {
        Some(Self {
            page_table: PageTable::try_new()?,
            areas: Vec::new(),
            vmas: VmaSpace::default(),
            mapping_epoch: 0,
            future_lock: LockMode::Unlocked,
            tlb: AddressSpaceTlb::default(),
        })
    }
    pub(crate) fn active_cpus(&self) -> Arc<AtomicUsize> {
        self.tlb.active_cpus.clone()
    }

    fn try_new_user() -> Option<Self> {
        let mut space = Self::try_new_bare()?;
        #[cfg(target_arch = "riscv64")]
        space.page_table.share_kernel_root();
        #[cfg(not(target_arch = "riscv64"))]
        if !space.try_map_trampoline() {
            return None;
        }
        Some(space)
    }

    pub fn token(&self) -> usize {
        self.page_table.token()
    }
    /// The address range must be vacant.
    #[cfg(not(target_arch = "riscv64"))]
    pub fn insert_framed_area(
        &mut self,
        start_va: VirtAddr,
        end_va: VirtAddr,
        permission: MapPermission,
    ) {
        assert!(
            self.try_insert_framed_area(start_va, end_va, permission),
            "out of frames for a framed area"
        );
    }

    pub(crate) fn try_insert_framed_area(
        &mut self,
        start_va: VirtAddr,
        end_va: VirtAddr,
        permission: MapPermission,
    ) -> bool {
        let mut area = MapArea::new(start_va, end_va, MapType::Framed, permission);
        for vpn in area.vpn_range {
            if !area.try_map_one(&mut self.page_table, vpn) {
                self.unmap_framed_area(area);
                return false;
            }
        }
        if permission.contains(MapPermission::U) && self.future_lock != LockMode::Unlocked {
            for page in area.data_frames.values_mut() {
                page.locked = true;
            }
        }
        self.mapping_epoch += 1;
        self.areas.push(area);
        true
    }
    fn framed_overlap_end(&self, range: &Range<VirtPageNum>) -> Option<VirtPageNum> {
        self.areas.iter().filter_map(|area| {
            let end = area.vpn_range.get_end();
            (area.vpn_range.get_start() < range.end && range.start < end).then_some(end)
        }).max()
    }

    fn overlap_end(&self, range: &Range<VirtPageNum>) -> Option<VirtPageNum> {
        self.framed_overlap_end(range).into_iter().chain(self.vmas.overlap_end(range)).max()
    }

    pub fn vacant(&self, range: &Range<VirtPageNum>) -> bool {
        self.overlap_end(range).is_none()
    }

    pub fn find_vacant(&self, mut start: VirtPageNum, pages: usize) -> Option<Range<VirtPageNum>> {
        loop {
            let range = self.vmas.find_vacant(start, pages)?;
            match self.framed_overlap_end(&range) {
                Some(next) => start = next,
                None => return Some(range),
            }
        }
    }

    pub(crate) fn mapped_file_ranges(&self, range: &Range<VirtPageNum>)
        -> Vec<(Arc<dyn crate::fs::OpenFile>, usize, usize)>
    {
        self.vmas.mapped_file_ranges(range)
    }

    pub(crate) fn check_remove_mappings(&self, range: &Range<VirtPageNum>) -> SysResult<()> {
        self.vmas.check_remove_mappings(range)
    }

    pub fn insert_vma(&mut self, range: Range<VirtPageNum>, permissions: MapPermission, backing: VmaBacking) {
        self.mapping_epoch += 1;
        self.vmas.insert(range, permissions, backing, LockMode::Unlocked);
    }

    /// Reserve the complete image stack range but fault in only a bounded top
    /// working set.  Used for unpublished exec images and the boot process.
    pub(crate) fn prepare_image_stack(&mut self, bottom: usize, required: usize) -> bool {
        if bottom % PAGE_SIZE != 0 || required > crate::config::USER_STACK_SIZE {
            return false;
        }
        let Some(top) = bottom.checked_add(crate::config::USER_STACK_SIZE).filter(|top| *top <= USER_END) else {
            return false;
        };
        let range = VirtPageNum(bottom / PAGE_SIZE)..VirtPageNum(top / PAGE_SIZE);
        if !self.vacant(&range) {
            return false;
        }
        self.insert_vma(
            range,
            MapPermission::R | MapPermission::W | MapPermission::U,
            VmaBacking::ImageStack,
        );
        let initial = required.max(4 * PAGE_SIZE).min(crate::config::USER_STACK_SIZE);
        let first = top - initial;
        for page in first / PAGE_SIZE..top / PAGE_SIZE {
            if !matches!(
                self.prepare_page_fault(VirtPageNum(page), MapPermission::W, false),
                PreparedFault::Done(PageFault::Resolved)
            ) {
                return false;
            }
        }
        true
    }

    pub(crate) fn check_future(&self, range: &Range<VirtPageNum>, limit: Option<usize>) -> SysResult<()> {
        if self.future_lock == LockMode::Unlocked {
            return Ok(());
        }
        self.check_locked_mapping(range, limit)
    }

    pub(crate) fn check_locked_mapping(&self, range: &Range<VirtPageNum>, limit: Option<usize>) -> SysResult<()> {
        if limit.is_some() {
            let added = (range.end.0 - range.start.0)
                .checked_sub(self.vmas.locked_in(range)).ok_or(Errno::ENOMEM)?;
            if added > self.lock_headroom(limit) {
                return Err(Errno::EAGAIN);
            }
        }
        Ok(())
    }

    pub(crate) fn map_new(
        &mut self,
        range: Range<VirtPageNum>,
        permissions: MapPermission,
        backing: VmaBacking,
        pages: Vec<ResidentPage>,
        replace: bool,
        lock: LockMode,
    ) -> SysResult<()> {
        if pages.is_empty() {
            if replace {
                self.munmap(range.clone())?;
            }
        } else {
            let mut tables = Vec::new();
            let mut flush = TlbBatch::new();
            let retired = self.vmas.install_populated(
                &mut self.page_table, range.start, permissions, pages, &mut tables, &mut flush,
            );
            flush.flush(&self.tlb, !tables.is_empty());
            drop(retired?);
        }
        self.mapping_epoch += 1;
        self.vmas.insert(range, permissions, backing, lock);
        Ok(())
    }

    pub(super) fn prepare_page_fault(&mut self, vpn: VirtPageNum, access: MapPermission, user_read: bool) -> PreparedFault {
        if let Some(page) = self.areas.iter_mut().find_map(|area| area.data_frames.get_mut(&vpn)) {
            return PreparedFault::Done(
                page.resident.write_fault(&mut self.page_table, vpn, page.permissions, access, &self.tlb),
            );
        }
        self.vmas.prepare_fault(&mut self.page_table, vpn, access, user_read, &self.tlb)
    }

    pub(super) fn finish_page_fault(
        &mut self,
        vpn: VirtPageNum,
        access: MapPermission,
        page: ResidentPage,
    ) -> PageFault {
        if let Some(existing) = self.areas.iter_mut().find_map(|area| area.data_frames.get_mut(&vpn)) {
            return existing
                .resident
                .write_fault(&mut self.page_table, vpn, existing.permissions, access, &self.tlb);
        }
        self.vmas.finish_fault(&mut self.page_table, vpn, access, page, &self.tlb)
    }

    pub(crate) fn pin_user_page(&self, vpn: VirtPageNum) -> Option<Arc<FrameTracker>> {
        self.vmas.pin(vpn).or_else(|| {
            self.areas.iter().find_map(|area| {
                area.data_frames.get(&vpn).map(|page| page.resident.frame.clone())
            })
        })
    }

    pub(crate) fn pin_present_readable_user_page(&self, va: usize) -> Option<Arc<FrameTracker>> {
        if va >= USER_END {
            return None;
        }
        let vpn = VirtAddr::from(va).floor();
        let required = PTEFlags::U | PTEFlags::R;
        let (ppn, flags) = self.page_table.translate(vpn)?;
        let frame = self.pin_user_page(vpn)?;
        (flags.contains(required) && frame.ppn == ppn).then_some(frame)
    }

    pub(crate) fn has_device_mapping(&self, dev: u64) -> bool {
        self.vmas.has_device_mapping(dev)
    }

    pub(crate) fn has_shared_writable_mapping(&self, identity: (u64, u64)) -> bool {
        self.vmas.has_shared_writable_mapping(identity)
    }

    pub(crate) fn is_user_page_resident(&self, vpn: VirtPageNum) -> bool {
        self.vmas.is_resident(vpn) || self.areas.iter().any(|area| {
            area.map_perm.contains(MapPermission::U) && area.data_frames.contains_key(&vpn)
        })
    }

    pub(crate) fn mincore_vec(&self, range: Range<VirtPageNum>) -> SysResult<Vec<u8>> {
        self.check_user_range(&range, MapPermission::empty())?;
        let mut out = Vec::with_capacity(range.end.0 - range.start.0);
        for raw in range.start.0..range.end.0 {
            out.push(u8::from(self.is_user_page_resident(VirtPageNum(raw))));
        }
        Ok(out)
    }

    pub(crate) fn vma_populate_access(&self, vpn: VirtPageNum) -> Option<MapPermission> {
        if self.translate(vpn).is_some() {
            return None;
        }
        let perms = self.vmas.permissions_at(vpn)?;
        if perms.contains(MapPermission::R) {
            Some(MapPermission::R)
        } else if perms.contains(MapPermission::X) {
            Some(MapPermission::X)
        } else {
            None
        }
    }

    pub(crate) fn is_shared_at(&self, vpn: VirtPageNum) -> bool {
        self.vmas.is_shared_at(vpn)
    }

    pub(crate) fn check_replace(&self, range: &Range<VirtPageNum>) -> SysResult<()> {
        // ELF segments and task resources follow their existing allocation lifecycle.
        if self.framed_overlap_end(range).is_some() || self.vmas.overlaps_executable(range) {
            return Err(Errno::EINVAL);
        }
        Ok(())
    }

    pub fn munmap(&mut self, range: Range<VirtPageNum>) -> SysResult<()> {
        self.check_replace(&range)?;
        let mut tables = Vec::new();
        let mut flush = TlbBatch::new();
        self.mapping_epoch += 1;
        let retired = self.vmas.unmap(&mut self.page_table, range, &mut tables, &mut flush);
        flush.flush(&self.tlb, !tables.is_empty());
        drop((retired, tables));
        Ok(())
    }

    pub(crate) fn remap_population(
        &self,
        old: &Range<VirtPageNum>,
        new_pages: usize,
        dest: Option<VirtPageNum>,
        may_move: bool,
        limit: Option<usize>,
    ) -> SysResult<Option<VmaBacking>> {
        if let Some(start) = dest {
            self.check_replace(&(start..VirtPageNum(start.0 + new_pages)))?;
        }
        self.vmas.remap_population(old, new_pages, dest, may_move, self.lock_headroom(limit))
    }

    pub(crate) fn mremap(
        &mut self,
        old_range: Range<VirtPageNum>,
        new_pages: usize,
        fixed_dest: Option<VirtPageNum>,
        may_move: bool,
        mmap_base: VirtPageNum,
        memlock_limit: Option<usize>,
        pages: Vec<ResidentPage>,
    ) -> SysResult<VirtPageNum> {
        if let Some(dest) = fixed_dest {
            let target = dest..VirtPageNum(dest.0 + new_pages);
            self.check_replace(&target)?;
        }
        let lock_headroom = if new_pages > old_range.end.0 - old_range.start.0 {
            self.lock_headroom(memlock_limit)
        } else {
            0
        };
        let framed = &self.areas;
        let vmas_ptr = &self.vmas as *const VmaSpace;
        let check_vacant = |range: &Range<VirtPageNum>| {
            framed.iter().all(|area| {
                let end = area.vpn_range.get_end();
                !(area.vpn_range.get_start() < range.end && range.start < end)
            }) && unsafe { (*vmas_ptr).overlap_end(range).is_none() }
        };
        let find_slot = |hint: VirtPageNum, pages: usize| {
            let search_from = |mut start: VirtPageNum| -> Option<Range<VirtPageNum>> {
                loop {
                    let end = VirtPageNum(start.0.checked_add(pages)?);
                    if end.0 > USER_END / PAGE_SIZE {
                        return None;
                    }
                    let range = start..end;
                    let framed_end = framed.iter().filter_map(|area| {
                        let a_end = area.vpn_range.get_end();
                        (area.vpn_range.get_start() < range.end && range.start < a_end).then_some(a_end)
                    }).max();
                    let vma_end = unsafe { (*vmas_ptr).overlap_end(&range) };
                    match framed_end.into_iter().chain(vma_end).max() {
                        Some(next) => start = next,
                        None => return Some(range),
                    }
                }
            };
            search_from(hint.max(mmap_base)).or_else(|| search_from(mmap_base))
        };
        let mut tables = Vec::new();
        let mut flush = TlbBatch::new();
        let remapped = self.vmas.mremap(
            &mut self.page_table,
            old_range,
            new_pages,
            fixed_dest,
            may_move,
            lock_headroom,
            pages,
            find_slot,
            check_vacant,
            &mut tables,
            &mut flush,
        );
        flush.flush(&self.tlb, !tables.is_empty());
        let (start, retired) = remapped?;
        self.mapping_epoch += 1;
        drop((retired, tables));
        Ok(start)
    }

    pub(crate) fn maps_snapshot(&self) -> alloc::string::String {
        let mut out = alloc::string::String::new();
        self.vmas.format_maps(&mut out);
        out
    }

    pub(crate) fn invalidate_file_pages(&mut self, identity: (u64, u64), first_invalid: usize) {
        self.mapping_epoch += 1;
        self.vmas.invalidate_file_pages(&mut self.page_table, identity, first_invalid, &self.tlb);
    }

    pub(crate) fn check_user_range(
        &self,
        range: &Range<VirtPageNum>,
        permissions: MapPermission,
    ) -> SysResult<()> {
        let mut cursor = range.start;
        while cursor < range.end {
            cursor = if let Some(end) = self.vmas.covered_until(cursor, permissions) {
                end?
            } else {
                Self::framed_user_end(&self.areas, cursor)?
            };
        }
        Ok(())
    }

    fn framed_user_end(areas: &[MapArea], vpn: VirtPageNum) -> SysResult<VirtPageNum> {
        areas.iter().find(|area| {
            area.map_perm.contains(MapPermission::U)
                && area.vpn_range.get_start() <= vpn
                && vpn < area.vpn_range.get_end()
        }).map(|area| area.vpn_range.get_end()).ok_or(Errno::ENOMEM)
    }

    fn locked_framed_in(&self, range: &Range<VirtPageNum>) -> usize {
        self.areas.iter()
            .filter(|area| area.map_perm.contains(MapPermission::U))
            .flat_map(|area| area.data_frames.range(range.clone()))
            .filter(|(_, page)| page.locked)
            .count()
    }

    fn lock_headroom(&self, limit: Option<usize>) -> usize {
        limit.map_or(usize::MAX, |bytes| (bytes / PAGE_SIZE).saturating_sub(self.locked_pages()))
    }

    pub(crate) fn check_mlock(&self, range: &Range<VirtPageNum>, limit: Option<usize>) -> SysResult<()> {
        if limit == Some(0) {
            return Err(Errno::EPERM);
        }
        self.check_user_range(range, MapPermission::empty())?;
        if limit.is_some() {
            let added = (range.end.0 - range.start.0)
                .checked_sub(self.vmas.locked_in(range))
                .and_then(|n| n.checked_sub(self.locked_framed_in(range)))
                .ok_or(Errno::ENOMEM)?;
            if added > self.lock_headroom(limit) {
                return Err(Errno::ENOMEM);
            }
        }
        Ok(())
    }

    pub(crate) fn set_user_lock(
        &mut self,
        range: Range<VirtPageNum>,
        lock: LockMode,
        limit: Option<usize>,
    ) -> SysResult<()> {
        self.check_mlock(&range, limit)?;
        if cfg!(feature = "shared_zero_page") && lock != LockMode::Unlocked {
            self.vmas.materialize_zero_pages(&mut self.page_table, range.clone(), &self.tlb, None)?;
        }
        for area in self.areas.iter_mut().filter(|area| area.map_perm.contains(MapPermission::U)) {
            for (_, page) in area.data_frames.range_mut(range.clone()) {
                page.locked = lock != LockMode::Unlocked;
            }
        }
        self.mapping_epoch += 1;
        self.vmas.set_locked(range, lock);
        Ok(())
    }

    pub fn locked_pages(&self) -> usize {
        // Disjoint mappings are bounded by the user address space.
        self.vmas.locked_pages() + self.locked_framed_in(&(VirtPageNum(0)..VirtPageNum(USER_END / PAGE_SIZE)))
    }

    pub(crate) fn mapping_version(&self) -> (usize, usize) {
        (self.token(), self.mapping_epoch)
    }

    pub(crate) fn check_mlockall(&self, limit: Option<usize>) -> SysResult<()> {
        if let Some(bytes) = limit {
            if bytes == 0 {
                return Err(Errno::EPERM);
            }
            let framed: usize = self.areas.iter()
                .filter(|area| area.map_perm.contains(MapPermission::U))
                .map(|area| area.data_frames.len()).sum();
            if self.vmas.mapped_pages() + framed > bytes / PAGE_SIZE {
                return Err(Errno::ENOMEM);
            }
        }
        Ok(())
    }

    pub(crate) fn zero_page_count(&self) -> usize {
        if cfg!(feature = "shared_zero_page") { self.vmas.zero_page_count() } else { 0 }
    }

    pub(crate) fn lock_current(&mut self, lock: LockMode, private: Vec<ResidentPage>) -> SysResult<()> {
        if cfg!(feature = "shared_zero_page") {
            let user = VirtPageNum(0)..VirtPageNum(USER_END / PAGE_SIZE);
            self.vmas.materialize_zero_pages(&mut self.page_table, user, &self.tlb, Some(private))?;
        }
        self.set_all_locked(lock);
        Ok(())
    }

    pub fn unlock_all(&mut self) {
        self.future_lock = LockMode::Unlocked;
        self.set_all_locked(LockMode::Unlocked);
    }

    fn set_all_locked(&mut self, lock: LockMode) {
        self.mapping_epoch += 1;
        self.vmas.set_all_locked(lock);
        for area in self.areas.iter_mut().filter(|area| area.map_perm.contains(MapPermission::U)) {
            for page in area.data_frames.values_mut() {
                page.locked = lock != LockMode::Unlocked;
            }
        }
    }

    pub fn madvise(&mut self, range: Range<VirtPageNum>, advice: i32) -> SysResult<()> {
        // Linux can apply advice to mapped portions before reporting gaps.
        let covered = self.check_user_range(&range, MapPermission::U);
        if matches!(advice, 4 | 8) && self.locked_framed_in(&range) != 0 {
            return Err(Errno::EINVAL);
        }
        if matches!(advice, 4 | 8 | 10 | 11 | 18 | 19) {
            self.mapping_epoch += 1;
            self.vmas.madvise(&mut self.page_table, range, advice, &self.tlb)?;
        }
        covered
    }

    pub fn mprotect(&mut self, range: Range<VirtPageNum>, permissions: MapPermission) -> SysResult<()> {
        let areas = &self.areas;
        let mut has_framed = false;
        // Only resident pages have PTEs that can retain the previous permissions.
        let mut flush = TlbBatch::new();
        self.vmas.protect(&mut self.page_table, range.clone(), permissions, &mut flush, |vpn| {
            has_framed = true;
            Self::framed_user_end(areas, vpn)
        })?;
        self.mapping_epoch += 1;
        if has_framed {
            for area in &mut self.areas {
                for (&vpn, page) in area.data_frames.range_mut(range.clone()) {
                    page.permissions = permissions;
                    self.page_table.set_flags(vpn, page.resident.flags(permissions));
                    flush.record(vpn);
                }
            }
        }
        flush.flush(&self.tlb, false);
        if permissions.contains(MapPermission::X) {
            crate::arch::fence_icache();
        }
        Ok(())
    }

    /// 映射一个页并写入数据（用于信号 stub 等内核注入的用户页）
    pub fn insert_data_page(
        &mut self,
        start_va: VirtAddr,
        permission: MapPermission,
        data: &[u8],
    ) -> Option<PhysPageNum> {
        let end_va = VirtAddr::from(start_va.0 + PAGE_SIZE);
        let area = MapArea::new(start_va, end_va, MapType::Framed, permission);
        let data_opt = if data.is_empty() { None } else { Some(data) };
        self.push(area, data_opt);
        if permission.contains(MapPermission::X) {
            crate::arch::fence_icache();
        }
        self.translate(start_va.floor())
    }

    pub fn remove_area_with_start_vpn(&mut self, start_vpn: VirtPageNum) {
        if let Some(idx) = self
            .areas
            .iter()
            .position(|area| area.vpn_range.get_start() == start_vpn)
        {
            self.mapping_epoch += 1;
            let area = self.areas.remove(idx);
            self.unmap_framed_area(area);
        }
    }

    fn unmap_framed_area(&mut self, area: MapArea) {
        debug_assert_eq!(area.map_type, MapType::Framed);
        let mut tables = Vec::new();
        let mut flush = TlbBatch::new();
        for &vpn in area.data_frames.keys() {
            self.page_table.unmap_and_reclaim(vpn, &mut tables);
            flush.record(vpn);
        }
        flush.flush(&self.tlb, !tables.is_empty());
        drop((area, tables));
    }
    fn push(&mut self, mut map_area: MapArea, data: Option<&[u8]>) {
        map_area.map(&mut self.page_table);
        if let Some(data) = data {
            map_area.copy_data(&mut self.page_table, data, 0);
        }
        self.areas.push(map_area);
    }

    /// Mention that trampoline is not collected by areas.
    #[cfg(not(target_arch = "riscv64"))]
    fn map_trampoline(&mut self) {
        assert!(self.try_map_trampoline(), "out of page-table frames for the trampoline");
    }

    #[cfg(not(target_arch = "riscv64"))]
    fn try_map_trampoline(&mut self) -> bool {
        match CurrentArch::trampoline_paddr() {
            Some(pa) => self.page_table.try_map(
                VirtAddr::from(TRAMPOLINE).into(),
                pa.into(),
                PTEFlags::R | PTEFlags::X,
            ),
            None => true,
        }
    }

    /// Without kernel stacks.
    pub fn new_kernel() -> Self {
        let mut memory_set = Self::new_bare();
        memory_set.tlb.shared_kernel = true;
        #[cfg(not(target_arch = "riscv64"))]
        memory_set.map_trampoline();
        let regions = CurrentArch::kernel_regions(crate::mm::frame_allocator::ram_end());
        for region in regions.iter() {
            println!("mapping {} [{:#x}, {:#x})", region.name, region.start, region.end);
            memory_set.push(
                MapArea::new(
                    region.start.into(),
                    region.end.into(),
                    MapType::Identical,
                    region.perm,
                ),
                None,
            );
        }
        #[cfg(target_arch = "riscv64")]
        memory_set.page_table.publish_kernel_root();
        memory_set
    }
    pub fn from_elf(source: Executable) -> SysResult<(Self, ElfHeaders)> {
        Self::load_elf(source, None)
    }

    pub fn from_exec(source: Executable, path: &str) -> SysResult<(Self, ElfHeaders)> {
        Self::load_elf(source, Some(path))
    }

    fn load_elf(source: Executable, path: Option<&str>) -> SysResult<(Self, ElfHeaders)> {
        const PIE_BASE: usize = 0x0400_0000;
        const INTERPRETER_BASE: usize = 0x4000_0000;
        const HEAP_GAP: usize = 0x0400_0000;

        let (mut image, mut headers) = ElfImage::parse(source)?;
        let interpreter = match (path, headers.interpreter.as_deref()) {
            (_, None) => None,
            (None, Some(_)) => return Err(Errno::ENOEXEC), // Kernel-started init is static.
            (Some(path), Some(interpreter)) => {
                if crate::config::legacy_oscomp_image()
                    && image.is_official_basic(path, &headers)
                {
                    None
                } else {
                    match resolve_path(interpreter).and_then(|dentry| open_dentry_executable(&dentry)) {
                        Ok(source) => Some(source),
                        Err(Errno::ENOENT) if crate::config::legacy_oscomp_image() => {
                            let name = interpreter.rsplit('/').next().ok_or(Errno::ENOEXEC)?;
                            let source = if path.starts_with("musl/") && name.starts_with("ld-musl-") {
                                open_executable("musl/lib/libc.so")?
                            } else if path.starts_with("glibc/") && name.starts_with("ld-linux-") {
                                open_executable(&alloc::format!("glibc/lib/{}", name))?
                            } else {
                                return Err(Errno::ENOENT);
                            };
                            Some(source)
                        }
                        Err(errno) => return Err(errno),
                    }
                }
            }
        };
        image.load_at(&mut headers, if interpreter.is_some() { PIE_BASE } else { 0 })?;
        headers.stack_base = image.stack_base()?;

        #[cfg(target_arch = "riscv64")]
        let mut memory_set = Self::try_new_user().ok_or(Errno::ENOMEM)?;
        #[cfg(not(target_arch = "riscv64"))]
        let mut memory_set = Self::new_bare();
        #[cfg(not(target_arch = "riscv64"))]
        memory_set.map_trampoline();
        memory_set.map_elf_image(image);
        if let Some(source) = interpreter {
            if headers.program_addr.is_none() {
                return Err(Errno::ENOEXEC);
            }
            let (mut loader, mut loader_headers) = ElfImage::parse(source).map_err(|_| Errno::ELIBBAD)?;
            if loader_headers.interpreter.is_some() {
                return Err(Errno::ELIBBAD);
            }
            let stack_start = (headers.stack_base - PAGE_SIZE) / PAGE_SIZE;
            let stack_end = headers.stack_base + USER_STACK_SIZE + PAGE_SIZE;
            // Leave room for brk to grow even when the main image is linked high.
            let minimum_bias = INTERPRETER_BASE.max(stack_end + HEAP_GAP);
            headers.interpreter_base = loader
                .load_at(&mut loader_headers, minimum_bias)
                .map_err(|_| Errno::ELIBBAD)?;
            if loader.areas().iter().any(|(range, _)| {
                !memory_set.vacant(range)
                    || (range.start.0 < stack_end / PAGE_SIZE && range.end.0 > stack_start)
            }) {
                return Err(Errno::ELIBBAD);
            }
            headers.start_entry = loader_headers.entry;
            memory_set.map_elf_image(loader);
        }
        Ok((memory_set, headers))
    }

    fn map_elf_image(&mut self, image: ElfImage) {
        let image = Arc::new(image);
        for (range, permissions) in image.areas() {
            let address = range.start.0 * PAGE_SIZE;
            self.insert_vma(
                range,
                permissions,
                VmaBacking::Executable { image: Arc::clone(&image), address },
            );
        }
    }
    pub fn fork(&mut self) -> SysResult<Self> {
        let mut child = Self::try_new_user().ok_or(Errno::ENOMEM)?;

        for area in &self.areas {
            debug_assert_eq!(area.map_type, MapType::Framed);
            let mut new_area = MapArea::from_another(area);
            for (&vpn, page) in &area.data_frames {
                let resident = if page.permissions.contains(MapPermission::U) {
                    page.resident.share_private()
                } else {
                    // Trap contexts are written through direct kernel mappings.
                    page.resident.private_copy().map_err(|_| Errno::ENOMEM)?
                };
                if !child.page_table.try_map(vpn, resident.frame.ppn, resident.flags(page.permissions)) {
                    return Err(Errno::ENOMEM);
                }
                new_area.data_frames.insert(vpn, FramedPage { resident, permissions: page.permissions, locked: false });
            }
            child.areas.push(new_area);
        }
        child.vmas = self.vmas.fork_child(&mut child.page_table).ok_or(Errno::ENOMEM)?;

        // Commit the parent's write protection only after the child's mappings succeeded.
        let mut flush = TlbBatch::new();
        for area in &mut self.areas {
            for (&vpn, page) in &mut area.data_frames {
                if page.permissions.contains(MapPermission::U)
                    && page.resident.write_protect(&mut self.page_table, vpn, page.permissions)
                {
                    flush.record(vpn);
                }
            }
        }
        self.vmas.write_protect_private(&mut self.page_table, &mut flush);
        flush.flush(&self.tlb, false);
        Ok(child)
    }
    pub fn activate(&self) {
        crate::arch::activate_kernel_table(self.page_table.token());
    }
    pub fn translate(&self, vpn: VirtPageNum) -> Option<PhysPageNum> {
        self.page_table.translate(vpn).map(|(ppn, _)| ppn)
    }
    pub fn recycle_data_pages(&mut self) {
        debug_assert_eq!(self.tlb.active_cpus.load(Ordering::Acquire), 0);
        let retired = (core::mem::take(&mut self.vmas), core::mem::take(&mut self.areas));
        if CurrentArch::FLUSH_TLB_ON_DROP {
            crate::arch::local_flush_tlb();
        }
        drop(retired);
    }
}

impl Drop for MemorySet {
    fn drop(&mut self) {
        // Other CPUs either switched out or never used this root. A later
        // dispatch invalidates ASID-0 translations before using a new root.
        debug_assert_eq!(self.tlb.active_cpus.load(Ordering::Acquire), 0);
        if CurrentArch::FLUSH_TLB_ON_DROP {
            crate::arch::local_flush_tlb();
        }
    }
}

struct FramedPage {
    resident: ResidentPage,
    permissions: MapPermission,
    locked: bool,
}

pub struct MapArea {
    vpn_range: VPNRange,
    data_frames: BTreeMap<VirtPageNum, FramedPage>,
    map_type: MapType,
    map_perm: MapPermission,
}

impl MapArea {
    pub fn new(
        start_va: VirtAddr,
        end_va: VirtAddr,
        map_type: MapType,
        map_perm: MapPermission,
    ) -> Self {
        let start_vpn: VirtPageNum = start_va.floor();
        let end_vpn: VirtPageNum = end_va.ceil();
        Self {
            vpn_range: VPNRange::new(start_vpn, end_vpn),
            data_frames: BTreeMap::new(),
            map_type,
            map_perm,
        }
    }
    pub fn from_another(another: &MapArea) -> Self {
        Self {
            vpn_range: VPNRange::new(another.vpn_range.get_start(), another.vpn_range.get_end()),
            data_frames: BTreeMap::new(),
            map_type: another.map_type,
            map_perm: another.map_perm,
        }
    }
    fn try_map_one(&mut self, page_table: &mut PageTable, vpn: VirtPageNum) -> bool {
        let flags = self.map_perm.to_pte_flags();
        if self.map_type == MapType::Identical {
            #[cfg(target_arch = "riscv64")]
            let ppn = crate::arch::kernel_virt_to_phys(usize::from(VirtAddr::from(vpn))).floor();
            #[cfg(not(target_arch = "riscv64"))]
            let ppn = PhysPageNum(vpn.0);
            return page_table.try_map(vpn, ppn, flags);
        }
        let frame = match alloc_page() {
            Ok(frame) => frame,
            Err(_) => return false,
        };
        if !page_table.try_map(vpn, frame.ppn, flags) {
            return false;
        }
        let resident = ResidentPage::new(frame, false);
        self.data_frames.insert(vpn, FramedPage { resident, permissions: self.map_perm, locked: false });
        true
    }

    pub fn map(&mut self, page_table: &mut PageTable) {
        for vpn in self.vpn_range {
            assert!(self.try_map_one(page_table, vpn), "out of frames for a mapped area");
        }
    }

    /// data: start-aligned but maybe with shorter length
    /// assume that all frames were cleared before
    pub fn copy_data(&mut self, page_table: &mut PageTable, data: &[u8], offset: usize) {
        assert_eq!(self.map_type, MapType::Framed);
        let mut written = 0usize;
        let mut current_vpn = self.vpn_range.get_start();
        let mut page_off = offset % PAGE_SIZE;
        while written < data.len() {
            let n = (PAGE_SIZE - page_off).min(data.len() - written);
            let (ppn, _) = page_table.translate(current_vpn).unwrap();
            let dst = &mut ppn.get_bytes_array()[page_off..page_off + n];
            dst.copy_from_slice(&data[written..written + n]);
            written += n;
            page_off = 0;
            if written < data.len() {
                current_vpn.step();
            }
        }
    }
}

#[derive(Copy, Clone, PartialEq, Debug)]
pub enum MapType {
    Identical,
    Framed,
}

/// 两阶段缺页处理：在地址空间锁内完成 VMA 校验与快速路径；
/// 若需加载文件或 ELF 后备页，先释放地址空间锁再执行可能进入 OverlayFS `SleepMutex` 或磁盘 I/O 的加载，
/// 随后重新加锁复核并安装页表项，避免持自旋锁睡眠或逆序加锁。
pub(crate) fn fault_process_page(
    process: &Arc<crate::task::ProcessControlBlock>,
    expected_token: Option<usize>,
    vpn: VirtPageNum,
    access: MapPermission,
    try_lock: bool,
) -> PageFault {
    // Kernel accesses and mlock population must not install shared zero pages.
    resolve_page_fault(process, expected_token, vpn, access, try_lock, false)
}

fn resolve_page_fault(
    process: &Arc<crate::task::ProcessControlBlock>,
    expected_token: Option<usize>,
    vpn: VirtPageNum,
    access: MapPermission,
    try_lock: bool,
    user_read: bool,
) -> PageFault {
    let prepared = {
        let mut memory = if try_lock {
            let Some(guard) = process.try_memory_exclusive_access() else {
                return PageFault::Invalid;
            };
            guard
        } else {
            process.memory_exclusive_access()
        };
        if expected_token.map_or(false, |token| memory.space.token() != token) {
            return PageFault::Invalid;
        }
        memory.space.prepare_page_fault(vpn, access, user_read)
    };
    match prepared {
        PreparedFault::Done(fault) => fault,
        PreparedFault::Load { backing, offset } => {
            let page = match backing.load(offset) {
                Ok(page) => page,
                Err(fault) => return fault,
            };
            let mut memory = if try_lock {
                let Some(guard) = process.try_memory_exclusive_access() else {
                    return PageFault::Invalid;
                };
                guard
            } else {
                process.memory_exclusive_access()
            };
            if expected_token.map_or(false, |token| memory.space.token() != token) {
                return PageFault::Invalid;
            }
            memory.space.finish_page_fault(vpn, access, page)
        }
    }
}

/// Explicit population visits resident pages too: a write may still need to break COW.
pub(crate) fn populate_advice(
    process: &Arc<crate::task::ProcessControlBlock>,
    range: Range<VirtPageNum>,
    access: MapPermission,
) -> SysResult<()> {
    let version = process.memory_exclusive_access().space.mapping_version();
    let user_read = cfg!(feature = "shared_zero_page") && access == MapPermission::R;
    let mut result = Ok(());
    let mut vpn = range.start;
    while vpn < range.end {
        let mut memory = process.memory_exclusive_access();
        let space = &mut memory.space;
        if space.mapping_version() != version {
            return Err(Errno::EAGAIN);
        }
        let permissions = space.vmas.permissions_at(vpn).or_else(|| {
            space.areas.iter().find_map(|area| area.data_frames.get(&vpn).map(|page| page.permissions))
        });
        let Some(permissions) = permissions.filter(|p| p.contains(MapPermission::U)) else {
            // A hole does not stop population of later mappings. Skip sparse gaps in one step.
            result = Err(Errno::ENOMEM);
            vpn = space.areas.iter()
                .filter(|area| area.map_perm.contains(MapPermission::U))
                .map(|area| area.vpn_range.get_start())
                .filter(|&start| start > vpn)
                .chain(space.vmas.next_start(vpn))
                .min().unwrap_or(range.end);
            continue;
        };
        if !permissions.contains(access)
            || (access == MapPermission::R && permissions.contains(MapPermission::IMPLICIT_READ))
        {
            return Err(Errno::EINVAL);
        }
        let fault = match space.prepare_page_fault(vpn, access, user_read) {
            PreparedFault::Done(fault) => fault,
            PreparedFault::Load { backing, offset } => {
                drop(memory);
                let loaded = backing.load(offset);
                let mut memory = process.memory_exclusive_access();
                if memory.space.mapping_version() != version {
                    return Err(Errno::EAGAIN);
                }
                match loaded {
                    Ok(page) => memory.space.finish_page_fault(vpn, access, page),
                    Err(fault) => fault,
                }
            }
        };
        match fault {
            PageFault::Resolved => vpn.step(),
            PageFault::Invalid | PageFault::FileUnavailable(Errno::ENOMEM) => return Err(Errno::ENOMEM),
            PageFault::FileUnavailable(_) => return Err(Errno::EFAULT),
        }
    }
    result
}

pub(crate) fn populate_current(
    process: &Arc<crate::task::ProcessControlBlock>,
    version: (usize, usize),
) -> SysResult<()> {
    let ranges = {
        let memory = process.memory_exclusive_access();
        if memory.space.mapping_version() != version {
            return Err(Errno::EAGAIN);
        }
        memory.space.vmas.populate_ranges()
    };
    populate_ranges(process, version, ranges)
}

pub(crate) fn populate_ranges(
    process: &Arc<crate::task::ProcessControlBlock>,
    version: (usize, usize),
    ranges: impl IntoIterator<Item = (Range<VirtPageNum>, VmaBacking, MapPermission)>,
) -> SysResult<()> {
    for (range, backing, access) in ranges {
        for raw in range.start.0..range.end.0 {
            let vpn = VirtPageNum(raw);
            {
                let memory = process.memory_exclusive_access();
                if memory.space.mapping_version() != version {
                    return Err(Errno::EAGAIN);
                }
                if memory.space.vmas.is_resident(vpn) {
                    continue;
                }
            }
            let page = backing.load((raw - range.start.0) * PAGE_SIZE).map_err(|_| Errno::ENOMEM)?;
            let mut memory = process.memory_exclusive_access();
            if memory.space.mapping_version() != version {
                return Err(Errno::EAGAIN);
            }
            if memory.space.finish_page_fault(vpn, access, page) != PageFault::Resolved {
                return Err(Errno::ENOMEM);
            }
        }
    }
    Ok(())
}

pub(crate) fn populate_process_range(
    process: &Arc<crate::task::ProcessControlBlock>,
    range: Range<VirtPageNum>,
) -> SysResult<()> {
    for raw in range.start.0..range.end.0 {
        let vpn = VirtPageNum(raw);
        let access = process
            .memory_exclusive_access()
            .space
            .vma_populate_access(vpn);
        if let Some(access) = access {
            if fault_process_page(process, None, vpn, access, false) != PageFault::Resolved {
                return Err(Errno::ENOMEM);
            }
        }
    }
    Ok(())
}

/// 用户态缺页入口：找到当前进程，交给它的 MemorySet 处理。
pub fn handle_user_page_fault(stval: usize, access: MapPermission) -> PageFault {
    if stval >= USER_END {
        return PageFault::Invalid;
    }
    let vpn = VirtPageNum(stval / PAGE_SIZE);
    let process = crate::task::current_process();
    let user_read = cfg!(feature = "shared_zero_page") && access == MapPermission::R;
    resolve_page_fault(&process, None, vpn, access, false, user_read)
}

pub fn remap_test() {
    let Some(bounds) = CurrentArch::kernel_section_bounds() else {
        return;
    };
    let kernel_space = KERNEL_SPACE.lock();
    let mid_text: VirtAddr = ((bounds.text.0 + bounds.text.1) / 2).into();
    let mid_rodata: VirtAddr = ((bounds.rodata.0 + bounds.rodata.1) / 2).into();
    let mid_data: VirtAddr = ((bounds.data.0 + bounds.data.1) / 2).into();
    assert!(!kernel_space
        .page_table
        .translate(mid_text.floor())
        .unwrap()
        .1
        .contains(PTEFlags::W));
    assert!(!kernel_space
        .page_table
        .translate(mid_rodata.floor())
        .unwrap()
        .1
        .contains(PTEFlags::W));
    assert!(!kernel_space
        .page_table
        .translate(mid_data.floor())
        .unwrap()
        .1
        .contains(PTEFlags::X));
    println!("remap_test passed!");
}
