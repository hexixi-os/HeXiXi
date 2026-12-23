//! Binary buddy over a fixed slice of page descriptors.
//! Host tests: rustc --edition=2021 --test os/src/mm/buddy.rs -o buddy-test

#[path = "page_desc.rs"]
pub(crate) mod page_desc;

use core::sync::atomic::Ordering::Relaxed;
use page_desc::{Page, ALLOCATED, EXACT, FREE, NO_PAGE};

pub(crate) const MAX_ORDER: usize = 10;

pub(crate) struct Buddy<'a> {
    start: usize,
    pages: &'a [Page],
    heads: [usize; MAX_ORDER + 1],
}

impl<'a> Buddy<'a> {
    pub(crate) fn new(start: usize, pages: &'a [Page]) -> Self {
        assert!(start.checked_add(pages.len()).is_some());
        let mut buddy = Self { start, pages, heads: [NO_PAGE; MAX_ORDER + 1] };
        buddy.release_range(start, pages.len());
        buddy
    }

    fn page(&self, pfn: usize) -> &Page {
        &self.pages[pfn - self.start]
    }

    fn insert_free(&mut self, pfn: usize, order: usize) {
        let head = self.heads[order];
        let page = self.page(pfn);
        page.prev.store(NO_PAGE, Relaxed);
        page.next.store(head, Relaxed);
        page.order.store(order as u8, Relaxed);
        page.flags.store(FREE, Relaxed);
        if head != NO_PAGE {
            self.page(head).prev.store(pfn, Relaxed);
        }
        self.heads[order] = pfn;
    }

    fn remove_free(&mut self, pfn: usize, order: usize) {
        let page = self.page(pfn);
        let prev = page.prev.load(Relaxed);
        let next = page.next.load(Relaxed);
        page.flags.store(0, Relaxed);
        if prev == NO_PAGE {
            self.heads[order] = next;
        } else {
            self.page(prev).next.store(next, Relaxed);
        }
        if next != NO_PAGE {
            self.page(next).prev.store(prev, Relaxed);
        }
    }

    fn release_block(&mut self, mut pfn: usize, mut order: usize) {
        while order < MAX_ORDER {
            let other = pfn ^ (1 << order);
            let Some(page) = other.checked_sub(self.start).and_then(|index| self.pages.get(index)) else {
                break;
            };
            if page.flags.load(Relaxed) != FREE || page.order.load(Relaxed) as usize != order {
                break;
            }
            self.remove_free(other, order);
            pfn = pfn.min(other);
            order += 1;
        }
        self.insert_free(pfn, order);
    }

    fn release_range(&mut self, mut pfn: usize, mut count: usize) {
        while count != 0 {
            let size_order = (usize::BITS - 1 - count.leading_zeros()) as usize;
            let order = size_order.min(pfn.trailing_zeros() as usize).min(MAX_ORDER);
            self.release_block(pfn, order);
            pfn += 1 << order;
            count -= 1 << order;
        }
    }

    pub(crate) fn alloc_pages(&mut self, order: usize) -> Option<usize> {
        let available = order + self.heads.get(order..)?.iter().position(|&pfn| pfn != NO_PAGE)?;
        let pfn = self.heads[available];
        self.remove_free(pfn, available);
        for half in (order..available).rev() {
            self.insert_free(pfn + (1 << half), half);
        }
        let page = self.page(pfn);
        page.order.store(order as u8, Relaxed);
        page.flags.store(ALLOCATED, Relaxed);
        Some(pfn)
    }

    pub(crate) fn free_pages(&mut self, pfn: usize, order: usize) {
        let page = self.page(pfn);
        assert!(
            page.flags.load(Relaxed) == ALLOCATED && page.order.load(Relaxed) as usize == order,
            "invalid buddy free at PFN {pfn:#x}, order {order}"
        );
        assert_eq!(page.ref_count.load(Relaxed), 0);
        page.flags.store(0, Relaxed);
        self.release_block(pfn, order);
    }

    pub(crate) fn alloc_pages_exact(&mut self, count: usize) -> Option<usize> {
        if count == 0 || count > 1 << MAX_ORDER {
            return None;
        }
        let rounded = count.next_power_of_two();
        let pfn = self.alloc_pages(rounded.trailing_zeros() as usize)?;
        let page = self.page(pfn);
        page.next.store(count, Relaxed);
        page.flags.store(EXACT, Relaxed);
        self.release_range(pfn + count, rounded - count);
        Some(pfn)
    }

    pub(crate) fn free_pages_exact(&mut self, pfn: usize, count: usize) {
        let page = self.page(pfn);
        assert!(
            page.flags.load(Relaxed) == EXACT && page.next.load(Relaxed) == count,
            "invalid exact free at PFN {pfn:#x}, count {count}"
        );
        assert_eq!(page.ref_count.load(Relaxed), 0);
        page.flags.store(0, Relaxed);
        self.release_range(pfn, count);
    }
}

#[cfg(test)]
mod tests {
    use super::{Buddy, Page, MAX_ORDER};
    use std::collections::BTreeSet;

    fn descriptors(count: usize) -> Vec<Page> {
        (0..count).map(|_| Page::new()).collect()
    }

    #[test]
    fn splits_and_merges_through_all_orders() {
        let base = 1 << MAX_ORDER;
        let pages = descriptors(base);
        let mut buddy = Buddy::new(base, &pages);
        let first = buddy.alloc_pages(0).unwrap();
        let second = buddy.alloc_pages(0).unwrap();
        assert_eq!((first, second), (base, base + 1));
        buddy.free_pages(second, 0);
        assert_eq!(buddy.alloc_pages(MAX_ORDER), None);
        buddy.free_pages(first, 0);
        assert_eq!(buddy.alloc_pages(MAX_ORDER), Some(base));
    }

    #[test]
    fn removes_a_buddy_from_the_middle_of_a_free_list() {
        let pages = descriptors(8);
        let mut buddy = Buddy::new(0, &pages);
        let allocated: Vec<_> = (0..8).map(|_| buddy.alloc_pages(0).unwrap()).collect();
        for pfn in [0, 2, 4, 1] {
            buddy.free_pages(allocated[pfn], 0);
        }
        assert_eq!(buddy.alloc_pages(1), Some(0));
        assert_eq!(buddy.alloc_pages(0), Some(4));
        assert_eq!(buddy.alloc_pages(0), Some(2));
        assert_eq!(buddy.alloc_pages(0), None);
    }

    #[test]
    fn aligns_to_absolute_pfns_with_partial_edges() {
        let pages = descriptors(26);
        let mut buddy = Buddy::new(3, &pages);
        assert_eq!(buddy.alloc_pages(4), None);
        let block = buddy.alloc_pages(3).unwrap();
        assert_eq!(block % 8, 0);
        let mut seen: BTreeSet<_> = (block..block + 8).collect();
        while let Some(pfn) = buddy.alloc_pages(0) {
            assert!(seen.insert(pfn));
        }
        assert_eq!(seen, (3..29).collect());
    }

    #[test]
    fn exact_allocation_returns_its_tail_and_can_merge_again() {
        let pages = descriptors(8);
        let mut buddy = Buddy::new(64, &pages);
        assert_eq!(buddy.alloc_pages_exact(5), Some(64));
        assert_eq!(buddy.alloc_pages(1), Some(70));
        assert_eq!(buddy.alloc_pages_exact(1), Some(69));
        assert_eq!(buddy.alloc_pages(0), None);
        buddy.free_pages_exact(64, 5);
        assert_eq!(buddy.alloc_pages(3), None);
        buddy.free_pages_exact(69, 1);
        buddy.free_pages(70, 1);
        assert_eq!(buddy.alloc_pages(3), Some(64));
    }

    #[test]
    fn exact_allocations_release_every_size() {
        let count = 1 << MAX_ORDER;
        let pages = descriptors(count);
        let mut buddy = Buddy::new(0, &pages);
        for n in 1..=count {
            assert_eq!(buddy.alloc_pages_exact(n), Some(0));
            let tail: Vec<_> = std::iter::from_fn(|| buddy.alloc_pages(0)).collect();
            assert_eq!(tail.len(), count - n);
            assert_eq!(tail.iter().copied().collect::<BTreeSet<_>>(), (n..count).collect());
            for pfn in tail {
                buddy.free_pages(pfn, 0);
            }
            buddy.free_pages_exact(0, n);
        }
        assert_eq!(buddy.alloc_pages(MAX_ORDER), Some(0));
    }

    #[test]
    fn out_of_memory_and_invalid_requests_leave_free_blocks_intact() {
        let pages = descriptors(4);
        let mut buddy = Buddy::new(0, &pages);
        assert_eq!(buddy.alloc_pages(MAX_ORDER + 1), None);
        assert_eq!(buddy.alloc_pages_exact(0), None);
        assert_eq!(buddy.alloc_pages_exact(usize::MAX), None);
        assert_eq!(buddy.alloc_pages_exact(5), None);
        assert_eq!(buddy.alloc_pages(2), Some(0));
        assert_eq!(buddy.alloc_pages(0), None);
        assert_eq!(buddy.alloc_pages_exact(1), None);
        buddy.free_pages(0, 2);
        assert_eq!(buddy.alloc_pages_exact(4), Some(0));
    }

    #[test]
    #[should_panic(expected = "invalid exact free")]
    fn rejects_a_partial_exact_free() {
        let pages = descriptors(8);
        let mut buddy = Buddy::new(0, &pages);
        buddy.alloc_pages_exact(5).unwrap();
        buddy.free_pages_exact(0, 4);
    }
}
