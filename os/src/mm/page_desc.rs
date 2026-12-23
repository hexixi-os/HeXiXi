use core::sync::atomic::{AtomicU32, AtomicU8, AtomicUsize};

pub(crate) const FREE: u8 = 1;
pub(crate) const ALLOCATED: u8 = 2;
pub(crate) const EXACT: u8 = 4;
pub(crate) const NO_PAGE: usize = usize::MAX;

/// One descriptor for each managed PFN, indexed relative to the first PFN.
#[repr(C)]
pub(crate) struct Page {
    // Only pages handed out to callers have a reference. Magazine pages are
    // reserved from the buddy, but have no live reference.
    pub(crate) ref_count: AtomicU32,
    pub(crate) flags: AtomicU8,
    pub(crate) order: AtomicU8,
    // Intrusive free-list links protected by the buddy lock. For an exact
    // allocation's head, next records the page count instead.
    pub(super) prev: AtomicUsize,
    pub(super) next: AtomicUsize,
}

impl Page {
    pub(crate) const fn new() -> Self {
        Self {
            ref_count: AtomicU32::new(0),
            flags: AtomicU8::new(0),
            order: AtomicU8::new(0),
            prev: AtomicUsize::new(NO_PAGE),
            next: AtomicUsize::new(NO_PAGE),
        }
    }
}
