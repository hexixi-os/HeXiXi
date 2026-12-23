use hx_abi::Errno;
use hx_abi::SysResult;
use super::elf::ElfImage;
use super::memory_set::{AddressSpaceTlb, TlbBatch};
use super::resident::{alloc_page, shared_zero_page, ResidentPage};
use super::{FrameTracker, MapPermission, PageTable, PhysPageNumExt, VirtPageNum};
use crate::{config::PAGE_SIZE, fs::{self, OpenFile}, sync::IrqSpinLock};
use alloc::{collections::BTreeMap, sync::Arc, vec::Vec};
use core::ops::{Bound::Excluded, Range, RangeBounds};

pub const USER_END: usize = 1 << 38;

#[derive(PartialEq, Eq)]
pub enum PageFault {
    Resolved,
    Invalid,
    FileUnavailable(Errno),
}

pub(super) enum PreparedFault {
    Done(PageFault),
    Load {
        backing: VmaBacking,
        offset: usize,
    },
}

#[derive(Clone)]
pub enum VmaBacking {
    Anonymous,
    /// Fixed image stack: demand-zero and private CoW like anonymous
    /// memory, but not a movable or replaceable mmap allocation.
    ImageStack,
    SharedAnonymous {
        pages: Arc<IrqSpinLock<BTreeMap<usize, Arc<FrameTracker>>>>,
        offset: usize,
    },
    File {
        file: Arc<dyn OpenFile>,
        offset: usize,
        shared: bool,
        sysv: bool,
    },
    Executable {
        image: Arc<ElfImage>,
        address: usize,
    },
}

impl VmaBacking {
    pub fn anonymous(shared: bool) -> Self {
        if shared {
            Self::SharedAnonymous {
                pages: Arc::new(IrqSpinLock::new(BTreeMap::new())),
                offset: 0,
            }
        } else {
            Self::Anonymous
        }
    }

    pub fn file(file: Arc<dyn OpenFile>, offset: usize, shared: bool) -> Self {
        Self::File {
            file,
            offset,
            shared,
            sysv: false,
        }
    }

    fn advance(&mut self, bytes: usize) {
        match self {
            Self::File { offset, .. } | Self::SharedAnonymous { offset, .. } => *offset += bytes,
            Self::Executable { address, .. } => *address += bytes,
            Self::Anonymous | Self::ImageStack => (),
        }
    }

    fn is_shared(&self) -> bool {
        matches!(
            self,
            Self::SharedAnonymous { .. } | Self::File { shared: true, .. }
        )
    }

    pub fn allows(&self, permissions: MapPermission) -> bool {
        if let Self::File {
            file, shared: true, ..
        } = self
        {
            return !permissions.contains(MapPermission::W)
                || (file.writable() && fs::supports_mapped_writes(file.as_ref()));
        }
        true
    }

    pub(super) fn needs_unlocked_load(&self) -> bool {
        matches!(self, Self::File { .. } | Self::Executable { .. })
    }

    pub(crate) fn populate(&self, count: usize) -> SysResult<Vec<ResidentPage>> {
        let mut pages = Vec::new();
        for index in 0..count {
            pages.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
            pages.push(self.load(index * PAGE_SIZE).map_err(|_| Errno::ENOMEM)?);
        }
        Ok(pages)
    }

    pub(super) fn load(&self, bytes: usize) -> Result<ResidentPage, PageFault> {
        let (frame, copy_on_write) = match self {
            Self::Anonymous | Self::ImageStack => (alloc_page()?, false),
            Self::SharedAnonymous { pages, offset } => {
                let mut pages = pages.lock();
                let index = (offset + bytes) / PAGE_SIZE;
                let page = if let Some(page) = pages.get(&index) {
                    page.clone()
                } else {
                    let page = alloc_page()?;
                    pages.insert(index, page.clone());
                    page
                };
                (page, false)
            }
            Self::File {
                file,
                offset,
                shared,
                ..
            } => {
                let offset = offset + bytes;
                if offset >= fs::mapping_size(file.as_ref()).ok_or(PageFault::Invalid)? {
                    return Err(PageFault::FileUnavailable(Errno::EFAULT));
                }
                let page = fs::mapping_page(file.as_ref(), offset, *shared).map_err(PageFault::FileUnavailable)?;
                (page, !shared)
            }
            Self::Executable { image, address } => return load_elf_page(image, address + bytes),
        };
        Ok(ResidentPage::new(frame, copy_on_write))
    }
}

fn load_elf_page(image: &ElfImage, address: usize) -> Result<ResidentPage, PageFault> {
    let mut parts = image.page_parts(address).peekable();
    // A complete file page can be shared. Leave its writable mappings protected until a store.
    if let Some(&(0, offset, PAGE_SIZE)) = parts.peek() {
        if let Some(frame) = image.source().cached_page(offset) {
            return Ok(ResidentPage::new(frame, true));
        }
    }

    let frame = alloc_page()?;
    let page = frame.ppn.get_bytes_array();
    for (start, offset, len) in parts {
        if image.source().read_at(offset, &mut page[start..start + len]) != len {
            return Err(PageFault::Invalid);
        }
    }
    Ok(ResidentPage::new(frame, false))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockMode {
    Unlocked,
    OnFault,
    Eager,
}

#[derive(Clone)]
struct Vma {
    end: VirtPageNum,
    permissions: MapPermission,
    backing: VmaBacking,
    dont_fork: bool,
    wipe_on_fork: bool,
    lock: LockMode,
}

impl Vma {
    fn split_off(&mut self, start: VirtPageNum, vpn: VirtPageNum) -> Self {
        let mut right = self.clone();
        right.backing.advance((vpn.0 - start.0) * PAGE_SIZE);
        self.end = vpn;
        right
    }

    fn check_permissions(&self, permissions: MapPermission) -> SysResult<()> {
        if self.backing.allows(permissions) {
            Ok(())
        } else {
            Err(Errno::EACCES)
        }
    }

    fn compatible_with_anonymous(&self, other: &Self) -> bool {
        matches!(self.backing, VmaBacking::Anonymous)
            && self.permissions == other.permissions
            && self.lock == other.lock
            && self.dont_fork == other.dont_fork
            && self.wipe_on_fork == other.wipe_on_fork
    }
}

#[derive(Default)]
pub(super) struct VmaSpace {
    areas: BTreeMap<VirtPageNum, Vma>,
    pages: BTreeMap<VirtPageNum, ResidentPage>,
}

impl VmaSpace {
    pub(super) fn pin(&self, vpn: VirtPageNum) -> Option<Arc<FrameTracker>> {
        self.pages.get(&vpn).map(|page| page.frame.clone())
    }

    pub(super) fn insert(
        &mut self,
        range: Range<VirtPageNum>,
        permissions: MapPermission,
        backing: VmaBacking,
        lock: LockMode,
    ) {
        self.insert_mapping(
            range.start,
            Vma {
                end: range.end,
                permissions,
                backing,
                dont_fork: false,
                wipe_on_fork: false,
                lock,
            },
        );
    }

    fn insert_mapping(&mut self, start: VirtPageNum, area: Vma) {
        if !matches!(area.backing, VmaBacking::Anonymous) {
            self.areas.insert(start, area);
            return;
        }
        let end = area.end;
        let start = if let Some((&start, left)) = self.areas.range_mut(..=start).next_back()
            .filter(|(key, left)| **key < start && left.end == start && left.compatible_with_anonymous(&area))
        {
            left.end = end;
            start
        } else {
            self.areas.insert(start, area);
            start
        };
        if self.areas.contains_key(&end) {
            self.merge_adjacent(start, ..);
        }
    }

    fn merge_adjacent(&mut self, start: VirtPageNum, boundaries: impl RangeBounds<VirtPageNum>) -> VirtPageNum {
        let area = &self.areas[&start];
        let right_start = area.end;
        if !matches!(area.backing, VmaBacking::Anonymous) {
            return right_start;
        }
        let mut first = start;
        for (&previous, left) in self.areas.range(..start).rev() {
            if !boundaries.contains(&first) || left.end != first || !left.compatible_with_anonymous(area) {
                break;
            }
            first = previous;
        }
        let mut end = right_start;
        for (&next, right) in self.areas.range(right_start..) {
            if !boundaries.contains(&end) || next != end || !right.compatible_with_anonymous(area) {
                break;
            }
            end = right.end;
        }
        if first != start || end != right_start {
            let mut next = if first == start { right_start } else { self.areas[&first].end };
            while next < end {
                next = self.areas.remove(&next).unwrap().end;
            }
            self.areas.get_mut(&first).unwrap().end = end;
        }
        end
    }

    fn covering(
        areas: &BTreeMap<VirtPageNum, Vma>,
        vpn: VirtPageNum,
    ) -> Option<(VirtPageNum, &Vma)> {
        areas
            .range(..=vpn)
            .next_back()
            .filter(|(_, area)| vpn < area.end)
            .map(|(start, area)| (*start, area))
    }

    fn intersecting<'a>(
        &'a self,
        range: &Range<VirtPageNum>,
    ) -> impl Iterator<Item = (VirtPageNum, &'a Vma)> {
        let start = if range.is_empty() {
            range.end
        } else {
            Self::covering(&self.areas, range.start)
                .map_or(range.start, |(start, _)| start)
        };
        self.areas
            .range(start..range.end)
            .map(|(&start, area)| (start, area))
    }

    pub(super) fn covered_until(
        &self,
        vpn: VirtPageNum,
        permissions: MapPermission,
    ) -> Option<SysResult<VirtPageNum>> {
        Self::covering(&self.areas, vpn)
            .map(|(_, area)| area.check_permissions(permissions).map(|()| area.end))
    }

    pub(super) fn overlap_end(&self, range: &Range<VirtPageNum>) -> Option<VirtPageNum> {
        self.areas
            .range(..range.end)
            .next_back()
            .map(|(_, area)| area.end)
            .filter(|&end| range.start < end)
    }

    pub(super) fn find_vacant(&self, start: VirtPageNum, pages: usize) -> Option<Range<VirtPageNum>> {
        let candidate = |start: VirtPageNum| {
            let end = VirtPageNum(start.0.checked_add(pages)?);
            (end.0 <= USER_END / PAGE_SIZE).then_some(start..end)
        };
        let range = candidate(start)?;
        // The last overlap rules out every earlier start. Seek again only on conflict.
        let Some(next) = self.overlap_end(&range) else { return Some(range) };
        let mut range = candidate(next)?;
        for (&addr, area) in self.areas.range(next..) {
            if range.end <= addr {
                break;
            }
            range = candidate(area.end)?;
        }
        Some(range)
    }

    pub(super) fn overlaps_executable(&self, range: &Range<VirtPageNum>) -> bool {
        self.areas
            .range(..range.end)
            .rev()
            .take_while(|(_, area)| range.start < area.end)
            .any(|(_, area)| matches!(area.backing, VmaBacking::Executable { .. } | VmaBacking::ImageStack))
    }

    pub(super) fn has_device_mapping(&self, dev: u64) -> bool {
        self.areas.values().any(|area| match &area.backing {
            VmaBacking::File { file, .. } => {
                fs::file_identity(file.as_ref()).map_or(false, |(file_dev, _)| file_dev == dev)
            }
            VmaBacking::Executable { image, .. } => image.source().device_id() == Some(dev),
            _ => false,
        })
    }

    pub(super) fn mapped_file_ranges(
        &self,
        range: &Range<VirtPageNum>,
    ) -> Vec<(Arc<dyn OpenFile>, usize, usize)> {
        self.intersecting(range).filter_map(|(start, area)| {
            if let VmaBacking::File { file, offset, shared: true, .. } = &area.backing {
                let low = start.max(range.start);
                let high = area.end.min(range.end);
                Some((file.clone(), offset + (low.0 - start.0) * PAGE_SIZE, (high.0 - low.0) * PAGE_SIZE))
            } else {
                None
            }
        }).collect()
    }

    pub(super) fn check_remove_mappings(&self, range: &Range<VirtPageNum>) -> SysResult<()> {
        for (_, area) in self.intersecting(range) {
            if area.lock != LockMode::Unlocked {
                return Err(Errno::EINVAL);
            }
            match &area.backing {
                VmaBacking::File { file, shared: true, .. }
                    if area.permissions.contains(MapPermission::W) && file.writable() => {}
                VmaBacking::File { .. } => return Err(Errno::EACCES),
                VmaBacking::SharedAnonymous { .. } => return Err(Errno::EOPNOTSUPP),
                _ => return Err(Errno::EINVAL),
            }
        }
        Ok(())
    }

    pub(super) fn is_shared_at(&self, vpn: VirtPageNum) -> bool {
        Self::covering(&self.areas, vpn).map_or(false, |(_, area)| area.backing.is_shared())
    }

    fn split(&mut self, vpn: VirtPageNum) {
        if let Some((&start, area)) = self.areas.range_mut(..vpn).next_back() {
            if vpn < area.end {
                let right = area.split_off(start, vpn);
                self.areas.insert(vpn, right);
            }
        }
    }

    pub(super) fn protect(
        &mut self,
        table: &mut PageTable,
        range: Range<VirtPageNum>,
        permissions: MapPermission,
        flush: &mut TlbBatch,
        mut framed_until: impl FnMut(VirtPageNum) -> SysResult<VirtPageNum>,
    ) -> SysResult<()> {
        if range.is_empty() {
            return Ok(());
        }
        self.protect_areas(&range, permissions, &mut framed_until)?;
        for (&vpn, page) in self.pages.range(range) {
            table.set_flags(vpn, page.flags(permissions));
            flush.record(vpn);
        }
        Ok(())
    }

    fn protect_areas(
        &mut self,
        range: &Range<VirtPageNum>,
        permissions: MapPermission,
        framed_until: &mut impl FnMut(VirtPageNum) -> SysResult<VirtPageNum>,
    ) -> SysResult<()> {
        let mut cursor = range.start;
        let mut split_start = None;
        if let Some((&start, area)) = self.areas.range_mut(..=cursor).next_back()
            .filter(|(_, area)| cursor < area.end)
        {
            area.check_permissions(permissions)?;
            cursor = area.end;
            if range.end <= cursor {
                if area.permissions != permissions {
                    let can_merge = (start == range.start || cursor == range.end)
                        && matches!(area.backing, VmaBacking::Anonymous);
                    let right = (range.end < cursor).then(|| area.split_off(start, range.end));
                    if start < range.start {
                        let mut middle = area.split_off(start, range.start);
                        middle.permissions = permissions;
                        self.areas.insert(range.start, middle);
                    } else {
                        area.permissions = permissions;
                    }
                    if let Some(right) = right {
                        self.areas.insert(range.end, right);
                    }
                    if can_merge {
                        self.merge_adjacent(range.start, ..);
                    }
                }
                return Ok(());
            }
            split_start = (start < range.start).then_some(start);
        }

        // Validate the entire range before changing permissions or splitting any mapping.
        let mut split_end = None;
        for (&start, area) in self.areas.range((Excluded(range.start), Excluded(range.end))) {
            while cursor < start {
                cursor = framed_until(cursor)?;
            }
            if cursor < area.end {
                area.check_permissions(permissions)?;
                cursor = area.end;
                split_end = (range.end < cursor).then_some(start);
            }
        }
        while cursor < range.end {
            cursor = framed_until(cursor)?;
        }
        for (start, split) in [(split_start, range.start), (split_end, range.end)] {
            if let Some(start) = start {
                let right = self.areas.get_mut(&start).unwrap().split_off(start, split);
                self.areas.insert(split, right);
            }
        }
        for (_, area) in self.areas.range_mut(range.clone()) {
            area.permissions = permissions;
        }
        self.merge_anonymous(range);
        Ok(())
    }

    fn merge_anonymous(&mut self, range: &Range<VirtPageNum>) {
        let mut cursor = range.start;
        while cursor < range.end {
            let Some((&start, _)) = self.areas.range(cursor..range.end)
                .find(|(_, area)| matches!(area.backing, VmaBacking::Anonymous))
            else { break };
            // Only remove boundaries inside the update or at its two edges.
            cursor = self.merge_adjacent(start, range.start..=range.end);
        }
    }

    fn remove(&mut self, range: &Range<VirtPageNum>) {
        if range.is_empty() {
            return;
        }
        self.split(range.end);
        if let Some((_, area)) = self.areas.range_mut(..range.start).next_back() {
            area.end = area.end.min(range.start);
        }
        let mut starts = self.areas.range(range.clone()).map(|(&start, _)| start);
        if let Some(first) = starts.next() {
            let remaining: Vec<_> = starts.collect();
            for start in core::iter::once(first).chain(remaining) {
                self.areas.remove(&start);
            }
        }
    }

    // Reserve every page-table path before replacing even the first destination PTE.
    // Old frames remain live until the caller finishes the TLB shootdown.
    pub(super) fn install_populated(
        &mut self,
        table: &mut PageTable,
        start: VirtPageNum,
        perms: MapPermission,
        pages: Vec<ResidentPage>,
        tables: &mut Vec<FrameTracker>,
        flush: &mut TlbBatch,
    ) -> SysResult<Vec<Arc<FrameTracker>>> {
        if pages.is_empty() {
            return Ok(Vec::new());
        }
        let end = start.0 + pages.len();
        for raw in start.0..end {
            if !table.prepare_mapping(VirtPageNum(raw)) {
                for prepared in start.0..raw {
                    table.reclaim_empty_path(VirtPageNum(prepared), tables);
                }
                return Err(Errno::ENOMEM);
            }
        }
        self.remove(&(start..VirtPageNum(end)));
        let mut retired = Vec::new();
        for (raw, page) in (start.0..end).zip(pages) {
            let vpn = VirtPageNum(raw);
            table.install_prepared(vpn, page.frame.ppn, page.flags(perms));
            if let Some(old) = self.pages.insert(vpn, page) {
                flush.record(vpn);
                retired.push(old.frame);
            }
        }
        if perms.contains(MapPermission::X) {
            crate::arch::fence_icache();
        }
        Ok(retired)
    }

    pub(super) fn unmap(
        &mut self,
        table: &mut PageTable,
        range: Range<VirtPageNum>,
        tables: &mut Vec<FrameTracker>,
        flush: &mut TlbBatch,
    ) -> Vec<Arc<FrameTracker>> {
        self.remove(&range);
        self.retire_pages(table, range, tables, flush)
    }

    fn retire_pages(
        &mut self,
        table: &mut PageTable,
        range: Range<VirtPageNum>,
        tables: &mut Vec<FrameTracker>,
        flush: &mut TlbBatch,
    ) -> Vec<Arc<FrameTracker>> {
        let mut vpns = self.pages.range(range).map(|(&vpn, _)| vpn);
        let Some(first) = vpns.next() else { return Vec::new() };
        let remaining: Vec<_> = vpns.collect();
        let mut retired = Vec::with_capacity(remaining.len() + 1);
        let mut remaining = remaining.into_iter();
        let mut next = Some(first);
        while let Some(vpn) = next {
            table.unmap_leaf(vpn);
            flush.record(vpn);
            retired.push(self.pages.remove(&vpn).unwrap().frame);
            // Sorted VPNs share a leaf until either directory index changes.
            next = remaining.next();
            if next.map_or(true, |n| n.indexes()[..2] != vpn.indexes()[..2]) {
                table.reclaim_empty_path(vpn, tables);
            }
        }
        retired
    }

    pub(super) fn invalidate_file_pages(
        &mut self,
        table: &mut PageTable,
        identity: (u64, u64),
        first_invalid: usize,
        tlb: &AddressSpaceTlb,
    ) {
        let mut vpns = Vec::new();
        for (&start, area) in &self.areas {
            if let VmaBacking::File { file, offset, .. } = &area.backing {
                if fs::file_identity(file.as_ref()) == Some(identity) {
                    let skip = first_invalid.saturating_sub(*offset) / PAGE_SIZE;
                    let first = VirtPageNum(start.0 + skip);
                    if first < area.end {
                        vpns.extend(self.pages.range(first..area.end).map(|(&vpn, _)| vpn));
                    }
                }
            }
        }
        let mut retired = Vec::with_capacity(vpns.len());
        let mut tables = Vec::new();
        let mut flush = TlbBatch::new();
        for vpn in vpns {
            table.unmap_and_reclaim(vpn, &mut tables);
            flush.record(vpn);
            retired.push(self.pages.remove(&vpn).unwrap().frame);
        }
        flush.flush(tlb, !tables.is_empty());
        drop((retired, tables));
    }

    pub(super) fn prepare_fault(
        &mut self,
        table: &mut PageTable,
        vpn: VirtPageNum,
        access: MapPermission,
        user_read: bool,
        tlb: &AddressSpaceTlb,
    ) -> PreparedFault {
        let (start, area) = match Self::covering(&self.areas, vpn) {
            Some(mapping) if mapping.1.permissions.contains(access) => mapping,
            _ => return PreparedFault::Done(PageFault::Invalid),
        };
        let permissions = area.permissions;
        if let Some(page) = self.pages.get_mut(&vpn) {
            return PreparedFault::Done(page.write_fault(table, vpn, permissions, access, tlb));
        }
        if user_read && area.lock == LockMode::Unlocked && matches!(area.backing, VmaBacking::Anonymous) {
            if let Some(page) = shared_zero_page() {
                return PreparedFault::Done(self.finish_fault(table, vpn, access, page, tlb));
            }
        }
        let offset = (vpn.0 - start.0) * PAGE_SIZE;
        if area.backing.needs_unlocked_load() {
            return PreparedFault::Load {
                backing: area.backing.clone(),
                offset,
            };
        }
        match area.backing.load(offset) {
            Ok(page) => PreparedFault::Done(self.finish_fault(table, vpn, access, page, tlb)),
            Err(fault) => PreparedFault::Done(fault),
        }
    }

    pub(super) fn finish_fault(
        &mut self,
        table: &mut PageTable,
        vpn: VirtPageNum,
        access: MapPermission,
        mut page: ResidentPage,
        tlb: &AddressSpaceTlb,
    ) -> PageFault {
        let (_, area) = match Self::covering(&self.areas, vpn) {
            Some(mapping) if mapping.1.permissions.contains(access) => mapping,
            _ => return PageFault::Invalid,
        };
        let permissions = area.permissions;
        if let Some(existing) = self.pages.get_mut(&vpn) {
            return existing.write_fault(table, vpn, permissions, access, tlb);
        }
        if access == MapPermission::W {
            if let Err(fault) = page.make_writable() {
                return fault;
            }
        }
        if !table.try_map(vpn, page.frame.ppn, page.flags(permissions)) {
            return PageFault::Invalid;
        }
        self.pages.insert(vpn, page);
        if permissions.contains(MapPermission::X) {
            crate::arch::fence_icache();
        }
        PageFault::Resolved
    }

    pub(super) fn fork_child(&self, table: &mut PageTable) -> Option<Self> {
        let mut child = Self::default();
        for (&start, area) in &self.areas {
            if !area.dont_fork {
                child.areas.insert(start, Vma { lock: LockMode::Unlocked, ..area.clone() });
            }
        }
        // Resident VPNs are sorted but may skip holes and entire VMAs.
        let mut current: Option<&Vma> = None;
        for (&vpn, page) in &self.pages {
            let area = match current {
                Some(area) if vpn < area.end => area,
                _ => Self::covering(&self.areas, vpn).unwrap().1,
            };
            current = Some(area);
            if area.dont_fork || area.wipe_on_fork {
                continue;
            }
            let page = if area.backing.is_shared() {
                page.clone()
            } else {
                page.share_private()
            };
            if !table.try_map(vpn, page.frame.ppn, page.flags(area.permissions)) {
                return None;
            }
            child.pages.insert(vpn, page);
        }
        Some(child)
    }

    pub(super) fn write_protect_private(&mut self, table: &mut PageTable, flush: &mut TlbBatch) {
        let mut current: Option<&Vma> = None;
        for (&vpn, page) in &mut self.pages {
            let area = match current {
                Some(area) if vpn < area.end => area,
                _ => Self::covering(&self.areas, vpn).unwrap().1,
            };
            current = Some(area);
            // A skipped page may still be CoW-shared with an older child.
            if area.dont_fork {
                continue;
            }
            if !area.backing.is_shared() && page.write_protect(table, vpn, area.permissions) {
                flush.record(vpn);
            }
        }
    }

    fn remap_source(
        &self,
        old_range: &Range<VirtPageNum>,
        new_pages: usize,
        fixed_dest: Option<VirtPageNum>,
        may_move: bool,
        lock_headroom: usize,
    ) -> SysResult<Vma> {
        let old_pages = old_range.end.0 - old_range.start.0;
        let check_end = VirtPageNum(old_range.start.0 + old_pages.max(1));
        // Verify [old_range.start, check_end) is contiguously mapped with uniform VMA properties.
        let (first_start, first_area) = Self::covering(&self.areas, old_range.start).ok_or(Errno::EFAULT)?;
        let perms = first_area.permissions;
        let wipe_on_fork = first_area.wipe_on_fork;
        let lock = first_area.lock;
        let mut mapping = first_area.clone();
        mapping.backing.advance((old_range.start.0 - first_start.0) * PAGE_SIZE);
        if matches!(mapping.backing, VmaBacking::Executable { .. } | VmaBacking::ImageStack) {
            return Err(Errno::EINVAL);
        }
        let mut cursor = first_area.end;
        while cursor < check_end {
            let (_, next) = Self::covering(&self.areas, cursor).ok_or(Errno::EFAULT)?;
            if next.permissions != perms || next.dont_fork != first_area.dont_fork
                || next.wipe_on_fork != wipe_on_fork || next.lock != lock
            {
                return Err(Errno::EFAULT);
            }
            cursor = next.end;
        }
        if old_pages == 0 && (!mapping.backing.is_shared() || (!may_move && fixed_dest.is_none())) {
            return Err(Errno::EINVAL);
        }
        // Source and fixed destination are disjoint. A shared alias (old_size == 0)
        // keeps the source locked, so it gets no credit for source pages.
        if lock != LockMode::Unlocked && new_pages > old_pages {
            let replaced = fixed_dest.map_or(0, |dest| {
                self.locked_in(&(dest..VirtPageNum(dest.0 + new_pages)))
            });
            if (new_pages - old_pages).saturating_sub(replaced) > lock_headroom {
                return Err(Errno::EAGAIN);
            }
        }
        Ok(mapping)
    }

    pub(super) fn remap_population(
        &self,
        old: &Range<VirtPageNum>,
        new_pages: usize,
        dest: Option<VirtPageNum>,
        may_move: bool,
        headroom: usize,
    ) -> SysResult<Option<VmaBacking>> {
        let mut source = self.remap_source(old, new_pages, dest, may_move, headroom)?;
        if source.lock != LockMode::Eager || !source.permissions.intersects(MapPermission::R | MapPermission::X) {
            return Ok(None);
        }
        source.backing.advance((old.end.0 - old.start.0) * PAGE_SIZE);
        Ok(Some(source.backing))
    }

    pub(super) fn mremap(
        &mut self,
        table: &mut PageTable,
        old_range: Range<VirtPageNum>,
        new_pages: usize,
        fixed_dest: Option<VirtPageNum>,
        may_move: bool,
        lock_headroom: usize,
        pages: Vec<ResidentPage>,
        vacant_at: impl FnOnce(VirtPageNum, usize) -> Option<Range<VirtPageNum>>,
        check_vacant: impl Fn(&Range<VirtPageNum>) -> bool,
        tables: &mut Vec<FrameTracker>,
        flush: &mut TlbBatch,
    ) -> SysResult<(VirtPageNum, Vec<Arc<FrameTracker>>)> {
        let old_pages = old_range.end.0 - old_range.start.0;
        let mut mapping = self.remap_source(&old_range, new_pages, fixed_dest, may_move, lock_headroom)?;
        let perms = mapping.permissions;
        if fixed_dest.is_none() && old_pages != 0 {
            if new_pages <= old_pages {
                let unmap_range = VirtPageNum(old_range.start.0 + new_pages)..old_range.end;
                let retired = if unmap_range.start < unmap_range.end {
                    self.unmap(table, unmap_range, tables, flush)
                } else {
                    Vec::new()
                };
                return Ok((old_range.start, retired));
            }
            let extra = old_range.end..VirtPageNum(old_range.start.0 + new_pages);
            if extra.end.0 <= USER_END / PAGE_SIZE && check_vacant(&extra) {
                let retired = self.install_populated(table, extra.start, perms, pages, tables, flush)?;
                mapping.backing.advance(old_pages * PAGE_SIZE);
                mapping.end = extra.end;
                self.insert_mapping(extra.start, mapping);
                return Ok((old_range.start, retired));
            }
            if !may_move {
                return Err(Errno::ENOMEM);
            }
        }

        let target = if let Some(dest) = fixed_dest {
            dest..VirtPageNum(dest.0 + new_pages)
        } else {
            vacant_at(old_range.end, new_pages).ok_or(Errno::ENOMEM)?
        };
        let copy_pages = old_pages.min(new_pages);
        let old_vpns: Vec<_> = self.pages.range(old_range.clone()).map(|(&vpn, _)| vpn).collect();
        let dest_for = |vpn: VirtPageNum| VirtPageNum(target.start.0 + (vpn.0 - old_range.start.0));
        let resident_to_move = old_vpns.partition_point(|vpn| vpn.0 - old_range.start.0 < copy_pages);
        let move_vpns = &old_vpns[..resident_to_move];
        // Prepare the destination page tables before altering either mapping.
        for (index, &vpn) in move_vpns.iter().enumerate() {
            if !table.prepare_mapping(dest_for(vpn)) {
                for &prepared in &move_vpns[..index] {
                    table.reclaim_empty_path(dest_for(prepared), tables);
                }
                return Err(Errno::ENOMEM);
            }
        }

        let tail = VirtPageNum(target.end.0 - pages.len());
        let mut retired = match self.install_populated(table, tail, perms, pages, tables, flush) {
            Ok(retired) => retired,
            Err(err) => {
                for &vpn in move_vpns {
                    table.reclaim_empty_path(dest_for(vpn), tables);
                }
                return Err(err);
            }
        };
        self.remove(&old_range);
        let mut moved_pages = Vec::with_capacity(resident_to_move);
        for &vpn in move_vpns {
            let page = self.pages.remove(&vpn).unwrap();
            let dest = dest_for(vpn);
            table.install_prepared(dest, page.frame.ppn, page.flags(perms));
            flush.record(dest);
            if let Some(previous) = self.pages.remove(&dest) {
                retired.push(previous.frame);
            }
            moved_pages.push((dest, page));
        }
        // The new PTEs keep their page tables alive during teardown of either range.
        for vpn in old_vpns {
            table.unmap_and_reclaim(vpn, tables);
            flush.record(vpn);
            if let Some(page) = self.pages.remove(&vpn) {
                retired.push(page.frame);
            }
        }
        if fixed_dest.is_some() {
            retired.extend(self.unmap(table, target.start..tail, tables, flush));
        }
        for (new_vpn, page) in moved_pages {
            self.pages.insert(new_vpn, page);
        }
        let dest_start = target.start;
        mapping.end = target.end;
        self.insert_mapping(dest_start, mapping);
        Ok((dest_start, retired))
    }

    pub(super) fn format_maps(&self, out: &mut alloc::string::String) {
        use core::fmt::Write;
        for (&start, area) in &self.areas {
            let r = if area.permissions.contains(MapPermission::R) { 'r' } else { '-' };
            let w = if area.permissions.contains(MapPermission::W) { 'w' } else { '-' };
            let x = if area.permissions.contains(MapPermission::X) { 'x' } else { '-' };
            let s = if area.backing.is_shared() { 's' } else { 'p' };
            let offset = match &area.backing {
                VmaBacking::File { offset, .. } | VmaBacking::SharedAnonymous { offset, .. } => *offset,
                VmaBacking::Executable { address, .. } => *address,
                VmaBacking::Anonymous | VmaBacking::ImageStack => 0,
            };
            let (dev, ino) = match &area.backing {
                VmaBacking::File { file, .. } => fs::file_identity(file.as_ref()).unwrap_or((0, 0)),
                _ => (0, 0),
            };
            let _ = writeln!(
                out,
                "{:08x}-{:08x} {}{}{}{} {:08x} {:02x}:{:02x} {}",
                start.0 * PAGE_SIZE,
                area.end.0 * PAGE_SIZE,
                r, w, x, s,
                offset,
                (dev >> 8) & 0xff,
                dev & 0xff,
                ino,
            );
        }
    }

    pub(super) fn zero_page_count(&self) -> usize {
        self.pages.values().filter(|page| page.is_zero_page()).count()
    }

    // Population skips present PTEs. Both mlock and MLOCK_ONFAULT must cover
    // existing zero pages under the same address-space lock as set_locked.
    pub(super) fn materialize_zero_pages(
        &mut self,
        table: &mut PageTable,
        range: Range<VirtPageNum>,
        tlb: &AddressSpaceTlb,
        mut prepared: Option<Vec<ResidentPage>>,
    ) -> SysResult<()> {
        for (&vpn, page) in self.pages.range_mut(range) {
            if page.is_zero_page() {
                let permissions = Self::covering(&self.areas, vpn).unwrap().1.permissions;
                if let Some(pool) = &mut prepared {
                    // A concurrent read can install another shared zero PTE during population.
                    let private = pool.pop().ok_or(Errno::EAGAIN)?;
                    table.remap(vpn, private.frame.ppn, private.flags(permissions));
                    tlb.flush_page(vpn);
                    *page = private;
                } else {
                    page.materialize(table, vpn, permissions, tlb).map_err(|_| Errno::ENOMEM)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn locked_in(&self, range: &Range<VirtPageNum>) -> usize {
        self.intersecting(range)
            .filter(|(_, area)| area.lock != LockMode::Unlocked)
            .map(|(start, area)| area.end.min(range.end).0 - start.max(range.start).0)
            .sum()
    }

    pub(super) fn locked_pages(&self) -> usize {
        self.areas
            .iter()
            .filter(|(_, area)| area.lock != LockMode::Unlocked)
            .map(|(start, area)| area.end.0 - start.0)
            .sum()
    }

    pub(super) fn mapped_pages(&self) -> usize {
        self.areas.iter().map(|(start, area)| area.end.0 - start.0).sum()
    }

    pub(super) fn populate_ranges(&self) -> Vec<(Range<VirtPageNum>, VmaBacking, MapPermission)> {
        self.areas.iter().filter_map(|(&start, area)| {
            let access = if area.permissions.contains(MapPermission::R) {
                MapPermission::R
            } else if area.permissions.contains(MapPermission::X) {
                MapPermission::X
            } else {
                return None; // PROT_NONE is charged, but cannot be faulted in.
            };
            Some((start..area.end, area.backing.clone(), access))
        }).collect()
    }

    pub(super) fn set_all_locked(&mut self, lock: LockMode) {
        for area in self.areas.values_mut() {
            area.lock = lock;
        }
    }

    pub(super) fn set_locked(&mut self, range: Range<VirtPageNum>, lock: LockMode) {
        self.split(range.start);
        self.split(range.end);
        for (_, area) in self.areas.range_mut(range.clone()) {
            area.lock = lock;
        }
        self.merge_anonymous(&range);
    }

    pub(super) fn madvise(
        &mut self,
        table: &mut PageTable,
        range: Range<VirtPageNum>,
        advice: i32,
        tlb: &AddressSpaceTlb,
    ) -> SysResult<()> {
        for (_, area) in self.intersecting(&range) {
            match advice {
                4 if area.lock != LockMode::Unlocked => return Err(Errno::EINVAL),
                8 if area.lock != LockMode::Unlocked || !matches!(area.backing, VmaBacking::Anonymous) => {
                    return Err(Errno::EINVAL);
                }
                18 if !matches!(area.backing, VmaBacking::Anonymous) => return Err(Errno::EINVAL),
                _ => {}
            }
        }
        match advice {
            4 => {
                let mut tables = Vec::new();
                let mut flush = TlbBatch::new();
                let retired = self.retire_pages(table, range, &mut tables, &mut flush);
                flush.flush(tlb, !tables.is_empty());
                drop((retired, tables));
            }
            10 | 11 | 18 | 19 => {
                self.split(range.start);
                self.split(range.end);
                for (_, area) in self.areas.range_mut(range.clone()) {
                    if matches!(advice, 10 | 11) {
                        // SysV attachments are inherited separately by ProcessMemory.
                        if !matches!(area.backing, VmaBacking::File { sysv: true, .. }) {
                            area.dont_fork = advice == 10;
                        }
                    } else {
                        area.wipe_on_fork = advice == 18;
                    }
                }
                self.merge_anonymous(&range);
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn has_shared_writable_mapping(&self, identity: (u64, u64)) -> bool {
        self.areas.values().any(|area| {
            matches!(
                &area.backing,
                VmaBacking::File { file, shared: true, .. }
                    if (area.permissions.contains(MapPermission::W) || file.writable())
                        && fs::file_identity(file.as_ref()) == Some(identity)
            )
        })
    }

    pub(super) fn is_resident(&self, vpn: VirtPageNum) -> bool {
        self.pages.contains_key(&vpn)
    }

    pub(super) fn permissions_at(&self, vpn: VirtPageNum) -> Option<MapPermission> {
        Self::covering(&self.areas, vpn).map(|(_, area)| area.permissions)
    }

    pub(super) fn next_start(&self, vpn: VirtPageNum) -> Option<VirtPageNum> {
        self.areas.range(VirtPageNum(vpn.0 + 1)..).next().map(|(&start, _)| start)
    }
}
