//! A user address space owns its mappings and their accounting, not a PID.
use super::{MemorySet, UserContextLease, VirtPageNum};
use crate::sync::IrqSpinLock;
use crate::syscall::sysvipc::{shm_attach_id, shm_detach_id, shm_undo_fork_attach, ShmAttachment};
use alloc::{sync::Arc, vec::Vec};
use core::{
    ops::Range,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};
use hx_abi::SysResult;
use hx_sync::IrqSpinGuard;

pub(crate) struct Mm {
    // The root is immutable for this object's lifetime; exec replaces the Mm.
    token: usize,
    active_cpus: Arc<AtomicUsize>,
    // A failed fork may undo provisional attachment counts without updating IPC timestamps.
    published: AtomicBool,
    leaving_pid: AtomicUsize,
    inner: IrqSpinLock<MmInner>,
}

pub(crate) struct MmInner {
    pub(crate) memory_set: MemorySet,
    pub(crate) brk_base: usize,
    pub(crate) brk: usize,
    pub(crate) mmap_top: usize,
    pub(crate) shm_attachments: Vec<ShmAttachment>,
}

impl Mm {
    pub(crate) fn new(memory_set: MemorySet, heap_base: usize) -> Arc<Self> {
        Self::from_inner(
            MmInner {
                memory_set,
                brk_base: heap_base,
                brk: heap_base,
                mmap_top: 0x1000_0000,
                shm_attachments: Vec::new(),
            },
            true,
        )
    }

    fn from_inner(inner: MmInner, published: bool) -> Arc<Self> {
        Arc::new(Self {
            token: inner.memory_set.token(),
            active_cpus: inner.memory_set.active_cpus(),
            published: AtomicBool::new(published),
            leaving_pid: AtomicUsize::new(0),
            // PCB (2) may inspect Mm (3); Mm must not acquire the PCB or bind a task.
            inner: IrqSpinLock::new_leveled(inner, 3, "User address space"),
        })
    }

    pub(crate) fn token(&self) -> usize {
        self.token
    }

    pub(crate) fn active_cpus(&self) -> Arc<AtomicUsize> {
        self.active_cpus.clone()
    }

    pub(crate) fn lock(&self) -> IrqSpinGuard<'_, MmInner> {
        self.inner.lock()
    }

    pub(super) fn try_lock(&self) -> Option<IrqSpinGuard<'_, MmInner>> {
        self.inner.try_lock()
    }

    pub(crate) fn fork(&self) -> SysResult<(Arc<Self>, UserContextLease)> {
        let mut inner = self.lock();
        let (memory_set, context) = inner.memory_set.fork()?;
        let shm_attachments = inner.shm_attachments.clone();
        for attachment in &shm_attachments {
            shm_attach_id(attachment.id);
        }
        Ok((
            Self::from_inner(
                MmInner {
                    memory_set,
                    brk_base: inner.brk_base,
                    brk: inner.brk,
                    mmap_top: inner.mmap_top,
                    shm_attachments,
                },
                false,
            ),
            context,
        ))
    }

    pub(crate) fn publish_fork(&self) {
        self.published.store(true, Ordering::Release);
    }

    pub(crate) fn group_leaving(&self, pid: usize) {
        self.leaving_pid.store(pid, Ordering::Relaxed);
    }
}

impl MmInner {
    pub(crate) fn unmap(&mut self, range: Range<VirtPageNum>, pid: usize) -> SysResult<()> {
        self.memory_set.munmap(range.clone())?;
        self.forget_shm_range(&range, pid);
        Ok(())
    }

    pub(crate) fn forget_shm_range(&mut self, range: &Range<VirtPageNum>, pid: usize) {
        self.shm_attachments.retain_mut(|attachment| {
            attachment.unmap(range);
            if attachment.ranges.is_empty() {
                shm_detach_id(attachment.id, pid);
                false
            } else {
                true
            }
        });
    }
}

impl Drop for Mm {
    fn drop(&mut self) {
        debug_assert_eq!(self.active_cpus.load(Ordering::Acquire), 0);
        let inner = self.inner.get_mut();
        debug_assert!(
            !inner.memory_set.has_user_contexts(),
            "live user context at Mm retirement"
        );
        let attachments = core::mem::take(&mut inner.shm_attachments);
        let published = self.published.load(Ordering::Acquire);
        let pid = self.leaving_pid.load(Ordering::Relaxed);
        for attachment in attachments {
            if published {
                shm_detach_id(attachment.id, pid);
            } else {
                shm_undo_fork_attach(attachment.id);
            }
        }
    }
}
