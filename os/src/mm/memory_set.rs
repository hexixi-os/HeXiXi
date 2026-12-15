use hx_abi::Errno;
use hx_abi::SysResult;
use super::elf::{ElfHeaders, ElfImage};
use super::resident::{alloc_page, ResidentPage};
use super::vma::{PageFault, PreparedFault, VmaBacking, VmaSpace, USER_END};
use super::{FrameTracker, MapPermission, PTEFlags, PageTable};
use super::{PhysPageNum, PhysPageNumExt, StepByOne, VPNRange, VirtAddr, VirtPageNum};
use crate::arch::{ArchMmu, CurrentArch};
use crate::config::{PAGE_SIZE, TRAMPOLINE, TRAP_CONTEXT_BASE, USER_STACK_SIZE};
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
    KERNEL_SPACE.lock().token()
}

pub struct MemorySet {
    page_table: PageTable,
    areas: Vec<MapArea>,
    vmas: VmaSpace,
    tlb: AddressSpaceTlb,
    // Supervisor-only, per-task mappings; never inherited as user memory.
    contexts: BTreeMap<usize, (u64, MapArea)>,
    next_context: usize,
    context_generation: u64,
}

/// Unforgeable slot capability tied to one address-space instance. Keeping
/// the TLB identity alive does not keep the page table or the mapping alive.
pub(crate) struct UserContextLease {
    address_space: Arc<AtomicUsize>,
    slot: usize,
    generation: u64,
    va: usize,
    ppn: PhysPageNum,
}

impl UserContextLease {
    pub(crate) fn user_va(&self) -> usize {
        self.va
    }

    pub(crate) fn ppn(&self) -> PhysPageNum {
        self.ppn
    }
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
            tlb: AddressSpaceTlb::default(),
            contexts: BTreeMap::new(),
            next_context: 0,
            context_generation: 0,
        })
    }
    pub(crate) fn active_cpus(&self) -> Arc<AtomicUsize> {
        self.tlb.active_cpus.clone()
    }

    pub fn token(&self) -> usize {
        self.page_table.token()
    }
    pub(crate) fn try_user_context(&mut self) -> Option<UserContextLease> {
        #[cfg(feature = "process_probe")]
        if crate::task::probe::fail(crate::task::probe::CONTEXT) {
            return None;
        }
        let slot = (self.next_context..).find(|slot| !self.contexts.contains_key(slot))?;
        let va = TRAP_CONTEXT_BASE.checked_sub(slot.checked_mul(PAGE_SIZE)?)?;
        // Keep the supervisor context within the upper canonical half on RV64.
        if va < 0usize.wrapping_sub(USER_END) {
            return None;
        }
        let generation = self.context_generation.checked_add(1)?;
        let mut area = MapArea::new(
            va.into(), (va + PAGE_SIZE).into(), MapType::Framed, MapPermission::R | MapPermission::W,
        );
        let vpn = VirtAddr::from(va).floor();
        if !area.try_map_one(&mut self.page_table, vpn) {
            self.unmap_framed_area(area);
            return None;
        }
        let ppn = area.data_frames[&vpn].resident.frame.ppn;
        self.contexts.insert(slot, (generation, area));
        self.next_context = slot + 1;
        self.context_generation = generation;
        Some(UserContextLease { address_space: self.active_cpus(), slot, generation, va, ppn })
    }

    pub(crate) fn owns_user_context(&self, lease: &UserContextLease) -> bool {
        Arc::ptr_eq(&self.tlb.active_cpus, &lease.address_space)
            && self.contexts.get(&lease.slot).map(|(generation, _)| *generation) == Some(lease.generation)
    }

    pub(crate) fn release_user_context(&mut self, lease: UserContextLease) {
        assert!(self.owns_user_context(&lease), "stale or foreign user context lease");
        let (_, area) = self.contexts.remove(&lease.slot).unwrap();
        self.unmap_framed_area(area);
        self.next_context = self.next_context.min(lease.slot);
    }

    #[cfg(feature = "process_probe")]
    pub(crate) fn context_count(&self) -> usize { self.contexts.len() }

    pub(super) fn has_user_contexts(&self) -> bool {
        !self.contexts.is_empty()
    }

    /// The address range must be vacant.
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
            let end = VirtPageNum(start.0.checked_add(pages)?);
            if end.0 > USER_END / PAGE_SIZE {
                return None;
            }
            let range = start..end;
            match self.overlap_end(&range) {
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

    pub fn insert_vma(&mut self, range: Range<VirtPageNum>, permissions: MapPermission, backing: VmaBacking) {
        self.vmas.insert(range, permissions, backing);
    }

    /// Only used during construction of an unpublished image. Keep the
    /// entire stack address range reserved, including all nonresident pages.
    /// Prefault the complete argument area before any sibling is retired.
    pub(crate) fn prepare_image_stack(&mut self, bottom: usize, required: usize) -> bool {
        if bottom % PAGE_SIZE != 0 || required > USER_STACK_SIZE {
            return false;
        }
        let Some(top) = bottom.checked_add(USER_STACK_SIZE).filter(|top| *top <= USER_END) else {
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
        // A small initial working set avoids extra faults in libc startup.
        let first = top - required.max(4 * PAGE_SIZE).min(USER_STACK_SIZE);
        for page in first / PAGE_SIZE..top / PAGE_SIZE {
            if !matches!(
                self.prepare_page_fault(VirtPageNum(page), MapPermission::W),
                PreparedFault::Done(PageFault::Resolved)
            ) {
                // Caller discards the entire unpublished image on failure.
                return false;
            }
        }
        true
    }

    pub(super) fn prepare_page_fault(&mut self, vpn: VirtPageNum, access: MapPermission) -> PreparedFault {
        if let Some(page) = self.areas.iter_mut().find_map(|area| area.data_frames.get_mut(&vpn)) {
            return PreparedFault::Done(
                page.resident.write_fault(&mut self.page_table, vpn, page.permissions, access, &self.tlb),
            );
        }
        self.vmas.prepare_fault(&mut self.page_table, vpn, access, &self.tlb)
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

    pub(crate) fn mincore_vec(&self, range: Range<VirtPageNum>) -> SysResult<Vec<u8>> {
        self.check_user_range(&range, MapPermission::empty())?;
        let mut out = Vec::with_capacity(range.end.0 - range.start.0);
        for raw in range.start.0..range.end.0 {
            let vpn = VirtPageNum(raw);
            let resident = self.vmas.is_resident(vpn)
                || self.areas.iter().any(|area| area.data_frames.contains_key(&vpn));
            out.push(u8::from(resident));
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

    pub fn munmap(&mut self, range: Range<VirtPageNum>) -> SysResult<()> {
        // ELF segments and task resources follow their existing allocation lifecycle.
        if self.framed_overlap_end(&range).is_some() || self.vmas.overlaps_image(&range) {
            return Err(Errno::EINVAL);
        }
        let mut tables = Vec::new();
        let mut flush = TlbBatch::new();
        let retired = self.vmas.unmap(&mut self.page_table, range, &mut tables, &mut flush);
        flush.flush(&self.tlb, !tables.is_empty());
        drop((retired, tables));
        Ok(())
    }

    pub fn mremap(
        &mut self,
        old_range: Range<VirtPageNum>,
        new_pages: usize,
        fixed_dest: Option<VirtPageNum>,
        may_move: bool,
        mmap_base: VirtPageNum,
    ) -> SysResult<VirtPageNum> {
        if let Some(dest) = fixed_dest {
            let target = dest..VirtPageNum(dest.0 + new_pages);
            if self.framed_overlap_end(&target).is_some() || self.vmas.overlaps_image(&target) {
                return Err(Errno::EINVAL);
            }
        }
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
            find_slot,
            check_vacant,
            &mut tables,
            &mut flush,
        );
        flush.flush(&self.tlb, !tables.is_empty());
        let (start, retired) = remapped?;
        drop((retired, tables));
        Ok(start)
    }

    pub(crate) fn maps_snapshot(&self) -> alloc::string::String {
        let mut out = alloc::string::String::new();
        self.vmas.format_maps(&mut out);
        out
    }

    pub(crate) fn invalidate_file_pages(&mut self, identity: (u64, u64), first_invalid: usize) {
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
                self.areas.iter().find(|area| {
                    area.map_perm.contains(MapPermission::U)
                        && area.vpn_range.get_start() <= cursor
                        && cursor < area.vpn_range.get_end()
                }).map(|area| area.vpn_range.get_end()).ok_or(Errno::ENOMEM)?
            };
        }
        Ok(())
    }

    pub fn set_vma_lock(&mut self, range: Range<VirtPageNum>, locked: bool) -> SysResult<()> {
        self.check_user_range(&range, MapPermission::empty())?;
        self.vmas.set_locked(range, locked);
        Ok(())
    }

    pub fn madvise(&mut self, range: Range<VirtPageNum>, advice: i32) -> SysResult<()> {
        // Linux can apply advice to mapped portions before reporting gaps.
        let covered = self.check_user_range(&range, MapPermission::U);
        if matches!(advice, 4 | 8 | 9 | 18 | 19) {
            self.vmas.madvise(&mut self.page_table, range, advice, &self.tlb)?;
        }
        covered
    }

    pub fn mprotect(&mut self, range: Range<VirtPageNum>, permissions: MapPermission) -> SysResult<()> {
        self.check_user_range(&range, permissions)?;
        self.vmas.protect(&mut self.page_table, range.clone(), permissions);
        for area in &mut self.areas {
            for (&vpn, page) in area.data_frames.range_mut(range.clone()) {
                page.permissions = permissions;
                self.page_table.set_flags(vpn, page.resident.flags(permissions));
            }
        }
        let mut flush = TlbBatch::new();
        for page in (range.start.0..range.end.0).take(TLB_BATCH_PAGES + 1) {
            flush.record(VirtPageNum(page));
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
    fn map_trampoline(&mut self) {
        assert!(self.try_map_trampoline(), "out of page-table frames for the trampoline");
    }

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

        let mut memory_set = Self::new_bare();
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
    pub(crate) fn fork(&mut self) -> SysResult<(Self, UserContextLease)> {
        let mut child = Self::try_new_bare().ok_or(Errno::ENOMEM)?;
        if !child.try_map_trampoline() {
            return Err(Errno::ENOMEM);
        }

        for area in &self.areas {
            debug_assert_eq!(area.map_type, MapType::Framed);
            let mut new_area = MapArea::from_another(area);
            for (&vpn, page) in &area.data_frames {
                let resident = if page.permissions.contains(MapPermission::U) {
                    page.resident.share_private()
                } else {
                    // Any other supervisor-only area is not eligible for user CoW.
                    page.resident.private_copy().map_err(|_| Errno::ENOMEM)?
                };
                if !child.page_table.try_map(vpn, resident.frame.ppn, resident.flags(page.permissions)) {
                    return Err(Errno::ENOMEM);
                }
                new_area.data_frames.insert(vpn, FramedPage { resident, permissions: page.permissions });
            }
            child.areas.push(new_area);
        }
        child.vmas = self.vmas.fork_child(&mut child.page_table).ok_or(Errno::ENOMEM)?;
        let context = child.try_user_context().ok_or(Errno::ENOMEM)?;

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
        Ok((child, context))
    }
    pub fn activate(&self) {
        crate::arch::activate_kernel_table(self.page_table.token());
    }
    pub fn translate(&self, vpn: VirtPageNum) -> Option<PhysPageNum> {
        self.page_table.translate(vpn).map(|(ppn, _)| ppn)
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
        let flags = PTEFlags::from_bits(self.map_perm.bits()).unwrap();
        if self.map_type == MapType::Identical {
            return page_table.try_map(vpn, PhysPageNum(vpn.0), flags);
        }
        let frame = match alloc_page() {
            Ok(frame) => frame,
            Err(_) => return false,
        };
        if !page_table.try_map(vpn, frame.ppn, flags) {
            return false;
        }
        let resident = ResidentPage::new(frame, false);
        self.data_frames.insert(vpn, FramedPage { resident, permissions: self.map_perm });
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

/// Inspect this Mm first; if the fault requires backing I/O, drop its lock
/// before loading and revalidate the mapping when installing the page.
pub(crate) fn fault_mm_page(
    mm: &super::Mm, vpn: VirtPageNum, access: MapPermission, try_lock: bool,
) -> PageFault {
    let lock = || if try_lock { mm.try_lock() } else { Some(mm.lock()) };
    let prepared = {
        let Some(mut inner) = lock() else { return PageFault::Invalid };
        inner.memory_set.prepare_page_fault(vpn, access)
    };
    match prepared {
        PreparedFault::Done(fault) => fault,
        PreparedFault::Load { .. } if try_lock => PageFault::Invalid,
        PreparedFault::Load { backing, offset } => {
            let page = match backing.load(offset) {
                Ok(page) => page,
                Err(fault) => return fault,
            };
            let Some(mut inner) = lock() else { return PageFault::Invalid };
            inner.memory_set.finish_page_fault(vpn, access, page)
        }
    }
}

pub(crate) fn populate_mm_range(mm: &super::Mm, range: Range<VirtPageNum>) -> SysResult<()> {
    mm.lock().memory_set.check_user_range(&range, MapPermission::empty())?;
    for raw in range.start.0..range.end.0 {
        let vpn = VirtPageNum(raw);
        let access = mm.lock().memory_set.vma_populate_access(vpn);
        if let Some(access) = access {
            if fault_mm_page(mm, vpn, access, false) != PageFault::Resolved {
                return Err(Errno::ENOMEM);
            }
        }
    }
    Ok(())
}

pub fn handle_user_page_fault(stval: usize, access: MapPermission) -> PageFault {
    if stval >= USER_END {
        return PageFault::Invalid;
    }
    let vpn = VirtPageNum(stval / PAGE_SIZE);
    fault_mm_page(&crate::task::current_mm(), vpn, access, false)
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
