//! Size classes and intrusive slab state. The caller owns and serializes the
//! backing pages, so the same allocator can be exercised without a kernel.
//! Host tests: rustc --edition=2021 --test os/src/mm/slub.rs -o slub-test

#[cfg(not(test))]
use crate::config::PAGE_SIZE;
#[cfg(test)]
const PAGE_SIZE: usize = 4096;
use core::{alloc::Layout, mem::size_of, ptr::NonNull};

const SIZE_CLASSES: [usize; 11] = [8, 16, 32, 64, 96, 128, 192, 256, 512, 1024, 2048];

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Allocation {
    Slab(usize),
    Pages(usize),
}

impl Allocation {
    pub(crate) fn for_layout(layout: Layout) -> Self {
        let size = layout.size().max(1);
        let align = layout.align();
        match SIZE_CLASSES.iter().position(|&class| class >= size && class % align == 0) {
            Some(index) => Self::Slab(index),
            // Exact buddy runs start aligned to their rounded-up order.
            None => Self::Pages((size.max(align) - 1) / PAGE_SIZE + 1),
        }
    }
}

struct FreeSlot {
    next: Option<NonNull<FreeSlot>>,
}

struct Slab {
    prev: Option<NonNull<Slab>>,
    next: Option<NonNull<Slab>>,
    free: Option<NonNull<FreeSlot>>,
    remaining: usize,
}

const SLAB_HEADER: usize = PAGE_SIZE - size_of::<Slab>();

struct Cache {
    partial: Option<NonNull<Slab>>,
    empty: Option<NonNull<Slab>>,
}

impl Cache {
    const EMPTY: Self = Self { partial: None, empty: None };

    unsafe fn push(&mut self, mut slab: NonNull<Slab>) {
        let header = slab.as_mut();
        header.prev = None;
        header.next = self.partial;
        if let Some(mut head) = self.partial {
            head.as_mut().prev = Some(slab);
        }
        self.partial = Some(slab);
    }

    unsafe fn remove(&mut self, mut slab: NonNull<Slab>) {
        let header = slab.as_mut();
        if let Some(mut prev) = header.prev {
            prev.as_mut().next = header.next;
        } else {
            self.partial = header.next;
        }
        if let Some(mut next) = header.next {
            next.as_mut().prev = header.prev;
        }
        header.prev = None;
        header.next = None;
    }
}

pub(crate) struct Slub {
    caches: [Cache; SIZE_CLASSES.len()],
}

// SAFETY: Slub owns its backing pages and accesses the links only through an
// exclusive borrow. Allocated slots are disjoint from the header and free slots.
unsafe impl Send for Slub {}

impl Slub {
    pub(crate) const fn new() -> Self {
        const EMPTY: Cache = Cache::EMPTY;
        Self { caches: [EMPTY; SIZE_CLASSES.len()] }
    }

    pub(crate) fn alloc(&mut self, class: usize) -> Option<NonNull<u8>> {
        let cache = &mut self.caches[class];
        // SAFETY: All list nodes are live pages exclusively managed by this cache.
        unsafe {
            if cache.partial.is_none() {
                let slab = cache.empty.take()?;
                cache.push(slab);
            }
            let mut slab = cache.partial.unwrap();
            let header = slab.as_mut();
            let slot = header.free.unwrap();
            header.free = slot.as_ref().next;
            header.remaining -= 1;
            if header.remaining == 0 {
                cache.remove(slab);
            }
            Some(slot.cast())
        }
    }

    /// Install a writable, exclusively owned page aligned to PAGE_SIZE.
    pub(crate) unsafe fn grow(&mut self, class: usize, page: NonNull<u8>) -> NonNull<u8> {
        let size = SIZE_CLASSES[class];
        let count = SLAB_HEADER / size;
        let slab = NonNull::new_unchecked(page.as_ptr().add(SLAB_HEADER).cast::<Slab>());
        let mut free = None;
        for index in (0..count).rev() {
            let slot = NonNull::new_unchecked(page.as_ptr().add(index * size).cast::<FreeSlot>());
            slot.as_ptr().write(FreeSlot { next: free });
            free = Some(slot);
        }
        slab.as_ptr().write(Slab { prev: None, next: None, free, remaining: count });
        self.caches[class].push(slab);
        self.alloc(class).unwrap()
    }

    /// Free a live slot of this class. The returned page is empty and unlinked.
    pub(crate) unsafe fn dealloc(&mut self, class: usize, ptr: NonNull<u8>) -> Option<NonNull<u8>> {
        let base = ptr.as_ptr().sub(ptr.as_ptr() as usize % PAGE_SIZE);
        let mut slab = NonNull::new_unchecked(base.add(SLAB_HEADER).cast::<Slab>());
        let header = slab.as_mut();
        let was_full = header.remaining == 0;
        let slot = ptr.cast::<FreeSlot>();
        slot.as_ptr().write(FreeSlot { next: header.free });
        header.free = Some(slot);
        header.remaining += 1;
        let now_empty = header.remaining == SLAB_HEADER / SIZE_CLASSES[class];
        let cache = &mut self.caches[class];
        if now_empty {
            if !was_full {
                cache.remove(slab);
            }
            if cache.empty.is_none() {
                cache.empty = Some(slab);
            } else {
                return Some(NonNull::new_unchecked(base));
            }
        } else if was_full {
            cache.push(slab);
        }
        None
    }

    pub(crate) fn reclaim_empty(&mut self) -> Option<NonNull<u8>> {
        let slab = self.caches.iter_mut().find_map(|cache| cache.empty.take())?;
        // SAFETY: The header lies at SLAB_HEADER inside the owned page.
        Some(unsafe { NonNull::new_unchecked(slab.as_ptr().cast::<u8>().sub(SLAB_HEADER)) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::alloc::{alloc, dealloc};
    use std::collections::BTreeSet;

    unsafe fn new_page() -> NonNull<u8> {
        NonNull::new(alloc(Layout::from_size_align(PAGE_SIZE, PAGE_SIZE).unwrap())).unwrap()
    }

    unsafe fn release_page(page: NonNull<u8>) {
        dealloc(page.as_ptr(), Layout::from_size_align(PAGE_SIZE, PAGE_SIZE).unwrap());
    }

    #[test]
    fn every_size_class_allocates_distinct_slots_and_recovers_its_page() {
        for (class, size) in SIZE_CLASSES.into_iter().enumerate() {
            assert_eq!(Allocation::for_layout(Layout::from_size_align(size, 8).unwrap()), Allocation::Slab(class));
            let mut slub = Slub::new();
            unsafe {
                let page = new_page();
                let first = slub.grow(class, page);
                let slots: Vec<_> = std::iter::once(first)
                    .chain(std::iter::from_fn(|| slub.alloc(class)))
                    .collect();
                assert_eq!(slots.len(), SLAB_HEADER / size);
                assert_eq!(slots.iter().copied().collect::<BTreeSet<_>>().len(), slots.len());
                for slot in slots {
                    assert!(slub.dealloc(class, slot).is_none());
                }
                assert_eq!(slub.reclaim_empty(), Some(page));
                assert_eq!(slub.reclaim_empty(), None);
                release_page(page);
            }
        }
    }

    #[test]
    fn size_class_strides_respect_every_supported_alignment() {
        for size in [0, 1, 8, 9, 16, 31, 64, 83, 96, 117, 192, 2048] {
            for shift in 0..=13 {
                let align = 1 << shift;
                let layout = Layout::from_size_align(size, align).unwrap();
                if let Allocation::Slab(class) = Allocation::for_layout(layout) {
                    let stride = SIZE_CLASSES[class];
                    assert!(stride >= size);
                    assert_eq!(stride % align, 0);
                    assert_eq!(PAGE_SIZE % align, 0);
                    let mut slub = Slub::new();
                    unsafe {
                        let page = new_page();
                        let first = slub.grow(class, page);
                        let slots: Vec<_> = std::iter::once(first)
                            .chain(std::iter::from_fn(|| slub.alloc(class)))
                            .collect();
                        for slot in slots {
                            assert_eq!(slot.as_ptr() as usize % align, 0);
                            assert!(slub.dealloc(class, slot).is_none());
                        }
                        release_page(slub.reclaim_empty().unwrap());
                    }
                } else {
                    assert!(align >= PAGE_SIZE);
                }
            }
        }
    }

    #[test]
    fn large_and_aligned_objects_use_page_runs() {
        for (size, align, pages) in [
            (2049, 8, 1), (4096, 4096, 1), (4097, 16, 2),
            (3 * PAGE_SIZE, 8192, 3), (16, 8192, 2), (1024, 65536, 16),
        ] {
            let layout = Layout::from_size_align(size, align).unwrap();
            assert_eq!(Allocation::for_layout(layout), Allocation::Pages(pages));
            let order_bytes = pages.next_power_of_two() * PAGE_SIZE;
            assert!(pages * PAGE_SIZE >= size);
            assert_eq!(order_bytes % align, 0);
        }
    }

    #[test]
    fn repeated_mixed_order_free_releases_all_slab_pages() {
        let class = 4;
        let mut slub = Slub::new();
        let mut live_pages = BTreeSet::new();
        for round in 0..48 {
            let mut slots = Vec::new();
            unsafe {
                for _ in 0..250 {
                    let slot = slub.alloc(class).unwrap_or_else(|| {
                        let page = new_page();
                        assert!(live_pages.insert(page));
                        slub.grow(class, page)
                    });
                    slots.push(slot);
                }
                slots.rotate_left(round % 250);
                for slot in slots {
                    if let Some(page) = slub.dealloc(class, slot) {
                        assert!(live_pages.remove(&page));
                        release_page(page);
                    }
                }
                assert_eq!(live_pages.len(), 1);
            }
        }
        unsafe {
            let page = slub.reclaim_empty().unwrap();
            assert!(live_pages.remove(&page));
            release_page(page);
        }
        assert!(live_pages.is_empty());
        assert_eq!(slub.reclaim_empty(), None);
    }
}
