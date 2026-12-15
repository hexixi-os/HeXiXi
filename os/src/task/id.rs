use super::ProcessControlBlock;
use crate::config::{KERNEL_STACK_SIZE, PAGE_SIZE, TRAMPOLINE, USER_STACK_SIZE};
use crate::mm::{MapPermission, MemorySet, Mm, PhysPageNum, UserContextLease, VirtAddr, KERNEL_SPACE};
use crate::sync::IrqSpinLock;
use alloc::{
    collections::BTreeSet,
    sync::{Arc, Weak},
    vec::Vec,
};
use lazy_static::*;

pub struct RecycleAllocator {
    current: usize,
    recycled: Vec<usize>,
}

impl RecycleAllocator {
    pub fn new() -> Self {
        RecycleAllocator {
            current: 0,
            recycled: Vec::new(),
        }
    }
    pub fn alloc(&mut self) -> usize {
        if let Some(id) = self.recycled.pop() {
            id
        } else {
            self.current += 1;
            self.current - 1
        }
    }
    pub fn dealloc(&mut self, id: usize) {
        assert!(id < self.current);
        assert!(
            !self.recycled.iter().any(|i| *i == id),
            "id {} has been deallocated!",
            id
        );
        self.recycled.push(id);
    }
}

struct PidAllocator {
    sequential: RecycleAllocator,
    reserved: BTreeSet<usize>,
}

lazy_static! {
    static ref PID_ALLOCATOR: IrqSpinLock<PidAllocator> = IrqSpinLock::new_leveled(PidAllocator {
        sequential: RecycleAllocator::new(),
        reserved: BTreeSet::new(),
    }, 6, "PID allocator");
    static ref KSTACK_ALLOCATOR: IrqSpinLock<RecycleAllocator> =
        IrqSpinLock::new_leveled(RecycleAllocator::new(), 6, "Kernel stack allocator");
}

pub const IDLE_PID: usize = 0;

#[cfg(feature = "process_probe")]
pub(super) fn live_ids() -> usize {
    let ids = PID_ALLOCATOR.lock();
    ids.sequential.current - ids.sequential.recycled.len()
        + ids.reserved.range(ids.sequential.current..).count()
}

#[cfg(feature = "process_probe")]
pub(super) fn live_stacks() -> usize {
    let stacks = KSTACK_ALLOCATOR.lock();
    stacks.current - stacks.recycled.len()
}

pub struct PidHandle(pub usize);

pub fn pid_alloc() -> PidHandle {
    let mut ids = PID_ALLOCATOR.lock();
    loop {
        let pid = ids.sequential.alloc();
        if !ids.reserved.contains(&pid) {
            return PidHandle(pid);
        }
    }
}

pub(crate) fn pid_alloc_exact(pid: usize) -> hx_abi::SysResult<PidHandle> {
    let mut ids = PID_ALLOCATOR.lock();
    if pid >= ids.sequential.current {
        if !ids.reserved.insert(pid) {
            return Err(hx_abi::Errno::EEXIST);
        }
    } else {
        let available = ids.sequential.recycled.iter().position(|&id| id == pid)
            .ok_or(hx_abi::Errno::EEXIST)?;
        ids.sequential.recycled.swap_remove(available);
    }
    Ok(PidHandle(pid))
}

impl Drop for PidHandle {
    fn drop(&mut self) {
        let mut ids = PID_ALLOCATOR.lock();
        ids.reserved.remove(&self.0);
        if self.0 < ids.sequential.current {
            ids.sequential.dealloc(self.0);
        }
    }
}

/// Return (bottom, top) of a kernel stack in kernel space.
pub fn kernel_stack_position(kstack_id: usize) -> (usize, usize) {
    let top = TRAMPOLINE - kstack_id * (KERNEL_STACK_SIZE + PAGE_SIZE);
    let bottom = top - KERNEL_STACK_SIZE;
    (bottom, top)
}

pub struct KernelStack(pub usize);

pub fn kstack_alloc() -> KernelStack {
    try_kstack_alloc().expect("out of kernel stack frames")
}

pub(super) fn try_kstack_alloc() -> Option<KernelStack> {
    let kstack_id = KSTACK_ALLOCATOR.lock().alloc();
    let (kstack_bottom, kstack_top) = kernel_stack_position(kstack_id);
    #[cfg(feature = "process_probe")]
    if super::probe::fail(super::probe::STACK) {
        KSTACK_ALLOCATOR.lock().dealloc(kstack_id);
        return None;
    }
    let mapped = KERNEL_SPACE.lock().try_insert_framed_area(
        kstack_bottom.into(),
        kstack_top.into(),
        MapPermission::R | MapPermission::W,
    );
    if mapped {
        // Harts may have cached an invalid translation before this stack existed.
        #[cfg(feature = "smp")]
        crate::arch::flush_tlb();
        Some(KernelStack(kstack_id))
    } else {
        KSTACK_ALLOCATOR.lock().dealloc(kstack_id);
        None
    }
}

impl Drop for KernelStack {
    fn drop(&mut self) {
        let (kernel_stack_bottom, _) = kernel_stack_position(self.0);
        let kernel_stack_bottom_va: VirtAddr = kernel_stack_bottom.into();
        KERNEL_SPACE
            .lock()
            .remove_area_with_start_vpn(kernel_stack_bottom_va.into());
        KSTACK_ALLOCATOR.lock().dealloc(self.0);
    }
}

impl KernelStack {
    pub fn get_top(&self) -> usize {
        let (_, kernel_stack_top) = kernel_stack_position(self.0);
        kernel_stack_top
    }
}

/// A task's trap mapping always retires against the Mm in which it was made.
/// The process image stack belongs to the Mm; only teaching thread stacks are
/// task-owned mappings. Linux clone always uses a user-owned stack.
pub(super) struct UserMapping {
    pub(super) mm: Arc<Mm>,
    context: Option<UserContextLease>,
    teaching_stack: Option<usize>,
}

impl Drop for UserMapping {
    fn drop(&mut self) {
        let mut inner = self.mm.lock();
        if let Some(base) = self.teaching_stack {
            inner.memory_set.remove_area_with_start_vpn(VirtAddr::from(base).into());
        }
        if let Some(context) = self.context.take() {
            inner.memory_set.release_user_context(context);
        }
    }
}

pub struct TaskUserRes {
    pub tid: usize,
    pub ustack_base: usize,
    process: Weak<ProcessControlBlock>,
    mapping: Option<UserMapping>,
}

impl TaskUserRes {
    pub(super) fn new(process: &Arc<ProcessControlBlock>, ustack_base: usize) -> Self {
        let mm = process.mm().unwrap();
        let context = Self::map_user_res(&mut mm.lock().memory_set, ustack_base)
            .expect("out of frames for initial user context");
        Self::for_fork(process, mm, ustack_base, context)
    }

    pub(super) fn for_fork(
        process: &Arc<ProcessControlBlock>, mm: Arc<Mm>, ustack_base: usize, context: UserContextLease,
    ) -> Self {
        let tid = process.inner_exclusive_access().alloc_tid();
        Self {
            tid, ustack_base, process: Arc::downgrade(process),
            mapping: Some(UserMapping { mm, context: Some(context), teaching_stack: None }),
        }
    }

    pub(super) fn try_for_thread(process: &Arc<ProcessControlBlock>, stack_hint: Option<usize>) -> Option<Self> {
        let mm = process.mm()?;
        let mut res = Self {
            tid: process.inner_exclusive_access().alloc_tid(),
            ustack_base: 0,
            process: Arc::downgrade(process),
            mapping: None,
        };
        let mut inner = mm.lock();
        let context = inner.memory_set.try_user_context()?;
        res.mapping = Some(UserMapping { mm: mm.clone(), context: Some(context), teaching_stack: None });
        if let Some(hint) = stack_hint {
            let pages = USER_STACK_SIZE / PAGE_SIZE;
            let range = inner.memory_set.find_vacant((hint / PAGE_SIZE).into(), pages + 2)?;
            res.ustack_base = (range.start.0 + 1) * PAGE_SIZE;
            if !inner.memory_set.try_insert_framed_area(
                res.ustack_base.into(), res.ustack_top().into(),
                MapPermission::R | MapPermission::W | MapPermission::U,
            ) {
                return None;
            }
            res.mapping.as_mut().unwrap().teaching_stack = Some(res.ustack_base);
        }
        drop(inner);
        Some(res)
    }

    pub(super) fn map_user_res(memory: &mut MemorySet, ustack_bottom: usize) -> Option<UserContextLease> {
        let context = memory.try_user_context()?;
        if !memory.try_insert_framed_area(
            ustack_bottom.into(), (ustack_bottom + USER_STACK_SIZE).into(),
            MapPermission::R | MapPermission::W | MapPermission::U,
        ) {
            memory.release_user_context(context);
            return None;
        }
        Some(context)
    }

    pub(super) fn take_mapping(&mut self) -> Option<UserMapping> { self.mapping.take() }

    pub(super) fn replace_image(&mut self, mm: Arc<Mm>, stack: usize, context: UserContextLease) -> Option<UserMapping> {
        self.ustack_base = stack;
        self.mapping.replace(UserMapping { mm, context: Some(context), teaching_stack: None })
    }

    pub(super) fn mm(&self) -> Option<&Arc<Mm>> { self.mapping.as_ref().map(|mapping| &mapping.mm) }

    pub fn trap_cx_user_va(&self) -> usize { self.mapping.as_ref().unwrap().context.as_ref().unwrap().user_va() }

    pub(super) fn trap_cx_ppn(&self) -> PhysPageNum { self.mapping.as_ref().unwrap().context.as_ref().unwrap().ppn() }

    pub fn ustack_top(&self) -> usize { self.ustack_base + USER_STACK_SIZE }
}

impl Drop for TaskUserRes {
    fn drop(&mut self) {
        drop(self.mapping.take());
        if let Some(process) = self.process.upgrade() {
            process.inner_exclusive_access().dealloc_tid(self.tid);
        }
    }
}
