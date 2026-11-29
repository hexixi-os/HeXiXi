use crate::{PhysPageNum, VirtPageNum};
use core::fmt::Debug;

/// Discrete steppable address/page number.
pub trait StepByOne {
    fn step(&mut self);
}

impl StepByOne for VirtPageNum {
    #[inline]
    fn step(&mut self) {
        self.0 += 1;
    }
}

impl StepByOne for PhysPageNum {
    #[inline]
    fn step(&mut self) {
        self.0 += 1;
    }
}

impl StepByOne for usize {
    #[inline]
    fn step(&mut self) {
        *self += 1;
    }
}

/// Half-open range `[l, r)` over a steppable page-number type.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SimpleRange<T>
where
    T: StepByOne + Copy + PartialEq + PartialOrd + Debug,
{
    l: T,
    r: T,
}

impl<T> SimpleRange<T>
where
    T: StepByOne + Copy + PartialEq + PartialOrd + Debug,
{
    pub fn new(start: T, end: T) -> Self {
        assert!(start <= end, "start {:?} > end {:?}!", start, end);
        Self { l: start, r: end }
    }

    #[inline]
    pub fn get_start(&self) -> T {
        self.l
    }

    #[inline]
    pub fn get_end(&self) -> T {
        self.r
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.l == self.r
    }

    #[inline]
    pub fn contains(&self, value: T) -> bool {
        self.l <= value && value < self.r
    }

    #[inline]
    pub fn overlaps(&self, other: &Self) -> bool {
        self.l < other.r && other.l < self.r
    }
}

impl<T> IntoIterator for SimpleRange<T>
where
    T: StepByOne + Copy + PartialEq + PartialOrd + Debug,
{
    type Item = T;
    type IntoIter = SimpleRangeIterator<T>;

    fn into_iter(self) -> Self::IntoIter {
        SimpleRangeIterator::new(self.l, self.r)
    }
}

pub struct SimpleRangeIterator<T>
where
    T: StepByOne + Copy + PartialEq + PartialOrd + Debug,
{
    current: T,
    end: T,
}

impl<T> SimpleRangeIterator<T>
where
    T: StepByOne + Copy + PartialEq + PartialOrd + Debug,
{
    pub fn new(l: T, r: T) -> Self {
        Self { current: l, end: r }
    }
}

impl<T> Iterator for SimpleRangeIterator<T>
where
    T: StepByOne + Copy + PartialEq + PartialOrd + Debug,
{
    type Item = T;

    fn next(&mut self) -> Option<Self::Item> {
        if self.current == self.end {
            None
        } else {
            let t = self.current;
            self.current.step();
            Some(t)
        }
    }
}

/// Half-open virtual page number range `[start, end)`.
pub type VPNRange = SimpleRange<VirtPageNum>;
/// Half-open physical page number range `[start, end)`.
pub type PPNRange = SimpleRange<PhysPageNum>;

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    #[test]
    fn vpn_range_iteration_and_overlap() {
        let r1 = VPNRange::new(VirtPageNum(10), VirtPageNum(13));
        assert!(!r1.is_empty());
        assert!(r1.contains(VirtPageNum(10)));
        assert!(!r1.contains(VirtPageNum(13)));
        let collected: Vec<usize> = r1.into_iter().map(|v| v.0).collect();
        assert_eq!(collected, [10, 11, 12]);

        let r2 = VPNRange::new(VirtPageNum(12), VirtPageNum(15));
        let r3 = VPNRange::new(VirtPageNum(13), VirtPageNum(16));
        assert!(r1.overlaps(&r2));
        assert!(!r1.overlaps(&r3));

        let empty = VPNRange::new(VirtPageNum(5), VirtPageNum(5));
        assert!(empty.is_empty());
        assert_eq!(empty.into_iter().count(), 0);
    }
}
