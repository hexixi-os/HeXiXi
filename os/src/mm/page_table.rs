use super::user_access::{copy_live_bytes, zero_live_bytes, UserValue};
use super::{
    frame_alloc, FrameTracker, MapPermission, PageFault, PhysAddr, PhysAddrExt, PhysPageNum,
    PhysPageNumExt, VirtAddr, VirtPageNum, USER_END,
};
use crate::arch::{ArchMmu, CurrentArch};
use crate::config::PAGE_SIZE;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

pub use hx_mm_types::PTEFlags;
use hx_mm_types::{GenericPageTable, MapError, PageTableMemory, RawPte, ReclaimedTables, PTE_PER_PAGE};

struct KernelTableMem {
    frames: Vec<FrameTracker>,
}

impl KernelTableMem {
    fn take_table(&mut self, ppn: PhysPageNum) -> FrameTracker {
        let index = self.frames.iter().position(|frame| frame.ppn == ppn).unwrap();
        self.frames.swap_remove(index)
    }
}

impl PageTableMemory for KernelTableMem {
    fn table_ref(&self, ppn: PhysPageNum) -> &[RawPte; PTE_PER_PAGE] {
        // The owning address space and kernel lock keep the walk path live.
        unsafe { &*ppn.bytes_ptr().cast() }
    }

    fn table_mut(&mut self, ppn: PhysPageNum) -> &mut [RawPte; PTE_PER_PAGE] {
        // Software page-table updates are serialized by the kernel.
        unsafe { &mut *ppn.bytes_ptr().cast() }
    }

    fn alloc_table(&mut self) -> Option<PhysPageNum> {
        let frame = frame_alloc()?;
        let ppn = frame.ppn;
        self.frames.push(frame);
        Some(ppn)
    }

    fn free_unpublished_table(&mut self, ppn: PhysPageNum) {
        drop(self.take_table(ppn));
    }

    fn publish_dir(&mut self, parent: PhysPageNum, index: usize, entry: RawPte) {
        // Hardware walkers may follow this pointer as soon as it becomes valid.
        #[cfg(feature = "smp")]
        core::sync::atomic::fence(core::sync::atomic::Ordering::Release);
        self.table_mut(parent)[index] = entry;
    }
}

pub struct PageTable(GenericPageTable<CurrentArch, KernelTableMem>);

impl PageTable {
    pub(super) fn try_new() -> Option<Self> {
        let frame = frame_alloc()?;
        let root = frame.ppn;
        let memory = KernelTableMem { frames: vec![frame] };
        Some(Self(GenericPageTable::new(root, memory)))
    }

    /// Create a temporary read-only view for translating user addresses.
    fn from_token(token: usize) -> Self {
        let memory = KernelTableMem { frames: Vec::new() };
        Self(GenericPageTable::new(CurrentArch::token_to_root(token), memory))
    }

    pub fn try_map(&mut self, vpn: VirtPageNum, ppn: PhysPageNum, flags: PTEFlags) -> bool {
        match self.0.map(vpn, ppn, flags) {
            Ok(()) => true,
            Err(MapError::OutOfMemory) => false,
            Err(err) => panic!("mapping VPN {:?} failed: {:?}", vpn, err),
        }
    }

    pub(super) fn prepare_mapping(&mut self, vpn: VirtPageNum) -> bool {
        self.0.prepare_mapping(vpn).is_ok()
    }

    /// Install a mapping after all required page-table frames have been prepared.
    pub(super) fn install_prepared(&mut self, vpn: VirtPageNum, ppn: PhysPageNum, flags: PTEFlags) {
        self.0.install_prepared(vpn, ppn, flags).unwrap();
    }

    pub(super) fn remap(&mut self, vpn: VirtPageNum, ppn: PhysPageNum, flags: PTEFlags) {
        self.0.remap(vpn, ppn, flags).unwrap();
    }

    /// Unlink empty non-root tables. The caller holds their frames until after the TLB flush.
    pub fn unmap_and_reclaim(&mut self, vpn: VirtPageNum, retired: &mut Vec<FrameTracker>) {
        let tables = self.0.unmap_and_reclaim(vpn).unwrap();
        self.retire_tables(tables, retired);
    }

    pub(super) fn reclaim_empty_path(&mut self, vpn: VirtPageNum, retired: &mut Vec<FrameTracker>) {
        let tables = self.0.reclaim_empty_path(vpn);
        self.retire_tables(tables, retired);
    }

    fn retire_tables(&mut self, tables: ReclaimedTables, retired: &mut Vec<FrameTracker>) {
        let memory = self.0.memory_mut();
        retired.extend(tables.iter().map(|ppn| memory.take_table(ppn)));
    }

    pub fn set_flags(&mut self, vpn: VirtPageNum, flags: PTEFlags) {
        // A nonresident page gets the new flags when its mapping is installed.
        let _ = self.0.set_flags(vpn, flags);
    }

    pub fn translate(&self, vpn: VirtPageNum) -> Option<(PhysPageNum, PTEFlags)> {
        self.0.translate(vpn)
    }

    #[cfg(target_arch = "riscv64")]
    pub(crate) fn translate_token_va(token: usize, va: VirtAddr) -> Option<PhysAddr> {
        Self::from_token(token).0.translate_va(va)
    }

    pub fn token(&self) -> usize {
        CurrentArch::root_to_token(self.0.root_ppn())
    }
}

/// 旧标量翻译接口的兜底页，使无效地址的访问不触及进程映射或其他内核数据。
#[repr(C, align(4096))]
struct DummyUserPage([u8; PAGE_SIZE]);

static mut DUMMY_USER_PAGE: DummyUserPage = DummyUserPage([0; PAGE_SIZE]);

fn dummy_user_page() -> *mut u8 {
    #[allow(unused_unsafe)]
    unsafe { core::ptr::addr_of_mut!(DUMMY_USER_PAGE) as *mut u8 }
}

/// 物理地址是否像“正常的用户页帧”：落在 [ekernel, ram_end) 内。
/// 之前 getcwd01 的内核 panic 就是 translate 出来 0x80201xxx（内核 .text 区）直接写崩的。
fn phys_addr_sane(pa: usize) -> bool {
    extern "C" {
        fn ekernel();
    }
    let start = crate::arch::kernel_virt_to_phys(ekernel as *const () as usize).0;
    let end = crate::mm::ram_end();
    pa >= start && pa < end
}

/// 发现异常页表项时打印一次现场（诊断用），然后调用方退回哑页
fn dummy_warned() -> bool {
    use core::sync::atomic::{AtomicBool, Ordering};
    static WARNED: AtomicBool = AtomicBool::new(false);
    WARNED.swap(true, Ordering::Relaxed)
}

fn report_bad_translation(token: usize, va: usize, pa: usize) {
    println!(
        "[bad-pte] pid={} va={:#x} pa={:#x} root_ppn={:#x} token={:#x} last_sys={}",
        crate::task::current_task()
            .map(|t| t.process.upgrade().map(|p| p.getpid()).unwrap_or(0))
            .unwrap_or(0),
        va,
        pa,
        CurrentArch::token_to_root(token).0,
        token,
        crate::syscall::LAST_SYSCALL.load(core::sync::atomic::Ordering::Relaxed)
    );
}

fn checked_phys_addr(token: usize, va: usize, pa: PhysAddr) -> Option<PhysAddr> {
    if phys_addr_sane(pa.0) {
        Some(pa)
    } else {
        if !dummy_warned() {
            report_bad_translation(token, va, pa.0);
        }
        None
    }
}

fn resolve_user_page(table: &PageTable, va: usize, access: MapPermission) -> Option<PhysPageNum> {
    if va >= USER_END {
        return None;
    }
    let vpn = VirtAddr::from(va).floor();
    if let Some((ppn, flags)) = table.translate(vpn) {
        let required = PTEFlags::U | access.to_pte_flags();
        if flags.contains(required) {
            return Some(ppn);
        }
        if access != MapPermission::W || !flags.contains(PTEFlags::U) {
            return None;
        }
        // Kernel copyout may need the same COW fault as a user store.
    }
    if let Some(task) = crate::task::current_task() {
        if let Some(process) = task.process.upgrade() {
            if let Some(mut inner) = process.try_inner_exclusive_access() {
                if inner.memory_set.token() == table.token()
                    && inner.memory_set.handle_page_fault(vpn, access) == PageFault::Resolved
                {
                    crate::arch::local_flush_tlb_page(va);
                    return table.translate(vpn).map(|(ppn, _)| ppn);
                }
            }
        }
    }
    None
}

pub fn translated_byte_buffer(
    token: usize,
    ptr: *const u8,
    len: usize,
    access: MapPermission,
) -> Option<Vec<UserSlice>> {
    let (buffers, copied) = translated_byte_prefix(token, ptr, len, access);
    (copied == len).then_some(buffers)
}

/// Translate through the first inaccessible page so callers can perform short I/O.
pub(crate) fn translated_byte_prefix(
    token: usize,
    ptr: *const u8,
    len: usize,
    access: MapPermission,
) -> (Vec<UserSlice>, usize) {
    let page_table = PageTable::from_token(token);
    let mut start = ptr as usize;
    let mut buffers = Vec::new();
    let Some(end) = start.checked_add(len) else { return (buffers, 0) };
    while start < end {
        let Some(ppn) = resolve_user_page(&page_table, start, access) else { break };
        let va = VirtAddr::from(start);
        let Some(pa) = checked_phys_addr(token, start, ppn.into()) else { break };
        let first = va.page_offset();
        let count = (end - start).min(PAGE_SIZE - first);
        pin_user_page(token, va.floor());
        buffers.push(UserSlice {
            ptr: (pa.kernel_address() + first) as *mut u8,
            len: count,
        });
        start += count;
    }
    (buffers, start - ptr as usize)
}

/// Require a NUL terminator before returning a path to a filesystem operation.
pub fn translated_path(token: usize, ptr: *const u8) -> Result<String, isize> {
    String::from_utf8(translated_c_bytes(token, ptr)?).map_err(|_| -84)
}

pub(crate) fn translated_c_bytes(token: usize, ptr: *const u8) -> Result<Vec<u8>, isize> {
    read_user_string(token, ptr, Vec::push).map_err(|(_, errno)| errno)
}

fn read_user_string<T: Default>(
    token: usize,
    ptr: *const u8,
    mut push: impl FnMut(&mut T, u8),
) -> Result<T, (T, isize)> {
    const PATH_MAX: usize = 4096;
    let page_table = PageTable::from_token(token);
    let mut string = T::default();
    let mut va = ptr as usize;
    let mut page_base = 0;
    for _ in 0..PATH_MAX {
        let offset = va % PAGE_SIZE;
        if page_base == 0 || offset == 0 {
            let Some(ppn) = resolve_user_page(&page_table, va, MapPermission::R) else {
                return Err((string, -14)); // EFAULT
            };
            page_base = match checked_phys_addr(token, va, ppn.into()) {
                Some(pa) => pa.kernel_address(),
                None => return Err((string, -14)),
            };
        }
        let ch = unsafe { u8::load((page_base + offset) as *const u8) };
        if ch == 0 {
            return Ok(string);
        }
        push(&mut string, ch);
        va += 1;
    }
    Err((string, -36)) // ENAMETOOLONG
}

fn typed_user_addr<T>(token: usize, va: usize, access: MapPermission) -> Option<PhysAddr> {
    if va % core::mem::align_of::<T>() != 0
        || core::mem::size_of::<T>() > PAGE_SIZE - va % PAGE_SIZE
    {
        return None;
    }
    let page_table = PageTable::from_token(token);
    let ppn = resolve_user_page(&page_table, va, access)?;
    let pa = PhysAddr(usize::from(PhysAddr::from(ppn)) + va % PAGE_SIZE);
    checked_phys_addr(token, va, pa)
}

pub(crate) fn futex_phys_addr(token: usize, va: usize) -> Option<PhysAddr> {
    typed_user_addr::<u32>(token, va, MapPermission::R)
}

pub(crate) fn read_user<T: UserValue>(token: usize, ptr: *const T) -> T {
    try_read_user(token, ptr).unwrap_or_else(|| unsafe { T::load(dummy_user_page().cast()) })
}

pub(crate) fn try_read_user<T: UserValue>(token: usize, ptr: *const T) -> Option<T> {
    let pa = typed_user_addr::<T>(token, ptr as usize, MapPermission::R)?;
    Some(unsafe { T::load(pa.kernel_address() as *const T) })
}

/// A validated copyout address. Consume it before scheduling or changing the mapping.
pub(crate) struct UserWrite<T>(*mut T);

impl<T: UserValue> UserWrite<T> {
    pub(crate) fn write(self, value: T) {
        unsafe { T::store(self.0, value) };
    }
}

pub(crate) fn prepare_user_write<T: UserValue>(token: usize, ptr: *mut T) -> Option<UserWrite<T>> {
    let pa = typed_user_addr::<T>(token, ptr as usize, MapPermission::W)?;
    Some(UserWrite(pa.kernel_address() as *mut T))
}

pub(crate) fn try_write_user<T: UserValue>(token: usize, ptr: *mut T, value: T) -> Option<()> {
    prepare_user_write(token, ptr)?.write(value);
    Some(())
}

pub(crate) fn write_user<T: UserValue>(token: usize, ptr: *mut T, value: T) {
    prepare_user_write(token, ptr)
        .unwrap_or_else(|| UserWrite(dummy_user_page().cast()))
        .write(value);
}

// User pages can be unmapped while a blocking syscall sleeps. Hold the frame in
// the TCB rather than on the kernel stack, which is not unwound on task exit.
fn pin_user_page(token: usize, vpn: VirtPageNum) {
    if let Some(task) = crate::task::current_task() {
        if let Some(process) = task.process.upgrade() {
            let page = {
                let inner = process.inner_exclusive_access();
                if inner.memory_set.token() == token {
                    inner.memory_set.pin_user_page(vpn)
                } else {
                    None
                }
            };
            if let Some(page) = page {
                task.inner_exclusive_access().user_io_frames.push(page);
            }
        }
    }
}

// Distinct virtual addresses and iovecs may alias the same physical frame.
pub struct UserSlice {
    ptr: *mut u8,
    len: usize,
}

impl UserSlice {
    /// Raw direct-map address for copying to or from another live range.
    pub(crate) fn as_ptr(&self) -> *const u8 {
        self.ptr
    }
    pub(crate) fn as_mut_ptr(&self) -> *mut u8 {
        self.ptr
    }
    pub fn len(&self) -> usize {
        self.len
    }

    /// Give a kernel consumer a stable slice for this part of a write syscall.
    pub(crate) fn read_with<R>(
        &self,
        _scratch: &mut Vec<u8>,
        consume: impl FnOnce(&[u8]) -> R,
    ) -> R {
        #[cfg(feature = "smp")]
        {
            _scratch.resize(self.len, 0);
            unsafe { copy_live_bytes(self.ptr, _scratch.as_mut_ptr(), self.len) };
            consume(_scratch)
        }
        #[cfg(not(feature = "smp"))]
        consume(unsafe { core::slice::from_raw_parts(self.ptr, self.len) })
    }

    /// Copy the number of bytes the kernel producer actually wrote back to userspace.
    pub(crate) fn write_with(
        &self,
        _scratch: &mut Vec<u8>,
        produce: impl FnOnce(&mut [u8]) -> usize,
    ) -> usize {
        #[cfg(feature = "smp")]
        {
            _scratch.resize(self.len, 0);
            let written = produce(_scratch);
            self.copy_from(&_scratch[..written]);
            written
        }
        #[cfg(not(feature = "smp"))]
        produce(unsafe { core::slice::from_raw_parts_mut(self.ptr, self.len) })
    }

    #[cfg(feature = "smp")]
    fn copy_from(&self, src: &[u8]) {
        assert!(src.len() <= self.len);
        unsafe { copy_live_bytes(src.as_ptr(), self.ptr, src.len()) };
    }
}

pub struct UserBuffer {
    pub buffers: Vec<UserSlice>,
}

impl UserBuffer {
    pub fn new(buffers: Vec<UserSlice>) -> Self {
        Self { buffers }
    }
    pub(crate) unsafe fn from_kernel_slice(ptr: *mut u8, len: usize) -> Self {
        Self {
            buffers: alloc::vec![UserSlice { ptr, len }],
        }
    }
    pub fn len(&self) -> usize {
        self.buffers.iter().map(UserSlice::len).sum()
    }

    pub(crate) fn copy_from(&self, src: &[u8]) {
        self.copy_from_two(src, &[]);
    }

    pub(crate) fn copy_from_two<'a>(&self, mut a: &'a [u8], mut b: &'a [u8]) {
        for buffer in &self.buffers {
            let mut offset = 0;
            while offset < buffer.len && (!a.is_empty() || !b.is_empty()) {
                let src = if !a.is_empty() { &mut a } else { &mut b };
                let take = src.len().min(buffer.len - offset);
                unsafe {
                    copy_live_bytes(src.as_ptr(), buffer.ptr.add(offset), take);
                }
                *src = &src[take..];
                offset += take;
            }
            if a.is_empty() && b.is_empty() {
                break;
            }
        }
    }

    pub(crate) fn fill_zero(&self) -> usize {
        let mut total = 0;
        for buffer in &self.buffers {
            unsafe { zero_live_bytes(buffer.ptr, buffer.len) };
            total += buffer.len;
        }
        total
    }
}

impl IntoIterator for UserBuffer {
    type Item = UserByte;
    type IntoIter = UserBufferIterator;
    fn into_iter(self) -> Self::IntoIter {
        UserBufferIterator {
            buffers: self.buffers,
            current_buffer: 0,
            current_idx: 0,
        }
    }
}

pub struct UserBufferIterator {
    buffers: Vec<UserSlice>,
    current_buffer: usize,
    current_idx: usize,
}

pub struct UserByte(*mut u8);

impl UserByte {
    pub(crate) fn read(self) -> u8 {
        unsafe { u8::load(self.0) }
    }

    pub(crate) fn write(self, byte: u8) {
        unsafe { u8::store(self.0, byte) };
    }
}

impl UserBufferIterator {
    pub(crate) fn copy_from_slice(&mut self, mut src: &[u8]) -> usize {
        let total = src.len();
        while !src.is_empty() {
            let Some(buffer) = self.buffers.get(self.current_buffer) else {
                break;
            };
            let avail = buffer.len - self.current_idx;
            let n = src.len().min(avail);
            unsafe {
                copy_live_bytes(src.as_ptr(), buffer.ptr.add(self.current_idx), n);
            }
            src = &src[n..];
            self.current_idx += n;
            if self.current_idx == buffer.len {
                self.current_buffer += 1;
                self.current_idx = 0;
            }
        }
        total - src.len()
    }

    pub(crate) fn copy_to_slice(&mut self, mut dst: &mut [u8]) -> usize {
        let total = dst.len();
        while !dst.is_empty() {
            let Some(buffer) = self.buffers.get(self.current_buffer) else {
                break;
            };
            let avail = buffer.len - self.current_idx;
            let n = dst.len().min(avail);
            unsafe {
                copy_live_bytes(buffer.ptr.add(self.current_idx), dst.as_mut_ptr(), n);
            }
            dst = &mut dst[n..];
            self.current_idx += n;
            if self.current_idx == buffer.len {
                self.current_buffer += 1;
                self.current_idx = 0;
            }
        }
        total - dst.len()
    }
}

impl Iterator for UserBufferIterator {
    type Item = UserByte;
    fn next(&mut self) -> Option<Self::Item> {
        let buffer = self.buffers.get(self.current_buffer)?;
        let ptr = unsafe { buffer.ptr.add(self.current_idx) };
        self.current_idx += 1;
        if self.current_idx == buffer.len {
            self.current_buffer += 1;
            self.current_idx = 0;
        }
        Some(UserByte(ptr))
    }
}
