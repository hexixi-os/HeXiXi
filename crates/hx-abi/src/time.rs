use crate::{Errno, SysResult};

pub const NSEC_PER_SEC: u64 = 1_000_000_000;
pub const USEC_PER_SEC: u64 = 1_000_000;

/// Linux POSIX clock IDs (`linux/time.h`).
pub const CLOCK_REALTIME: i32 = 0;
pub const CLOCK_MONOTONIC: i32 = 1;
pub const CLOCK_PROCESS_CPUTIME_ID: i32 = 2;
pub const CLOCK_THREAD_CPUTIME_ID: i32 = 3;
pub const CLOCK_MONOTONIC_RAW: i32 = 4;
pub const CLOCK_REALTIME_COARSE: i32 = 5;
pub const CLOCK_MONOTONIC_COARSE: i32 = 6;
pub const CLOCK_BOOTTIME: i32 = 7;
pub const CLOCK_REALTIME_ALARM: i32 = 8;
pub const CLOCK_BOOTTIME_ALARM: i32 = 9;
pub const CLOCK_TAI: i32 = 11;

/// Special `tv_nsec` values for `utimensat`.
pub const UTIME_NOW: i64 = (1 << 30) - 1;
pub const UTIME_OMIT: i64 = (1 << 30) - 2;

/// 64-bit Linux `struct timespec` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timespec {
    pub tv_sec: i64,
    pub tv_nsec: i64,
}

impl Timespec {
    #[inline]
    pub const fn new(tv_sec: i64, tv_nsec: i64) -> Self {
        Self { tv_sec, tv_nsec }
    }

    #[inline]
    pub const fn from_nanos(ns: u64) -> Self {
        Self {
            tv_sec: (ns / NSEC_PER_SEC) as i64,
            tv_nsec: (ns % NSEC_PER_SEC) as i64,
        }
    }

    /// Validates `tv_sec >= 0` and `0 <= tv_nsec < 1_000_000_000`, returning total nanoseconds.
    #[inline]
    pub const fn to_nanos_checked(&self) -> SysResult<u64> {
        if self.tv_sec < 0 || self.tv_nsec < 0 || self.tv_nsec >= NSEC_PER_SEC as i64 {
            return Err(Errno::EINVAL);
        }
        match (self.tv_sec as u64).checked_mul(NSEC_PER_SEC) {
            Some(sec_ns) => match sec_ns.checked_add(self.tv_nsec as u64) {
                Some(total) => Ok(total),
                None => Err(Errno::EOVERFLOW),
            },
            None => Err(Errno::EOVERFLOW),
        }
    }
}

/// 64-bit Linux `struct timeval` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timeval {
    pub tv_sec: i64,
    pub tv_usec: i64,
}

impl Timeval {
    #[inline]
    pub const fn new(tv_sec: i64, tv_usec: i64) -> Self {
        Self { tv_sec, tv_usec }
    }

    #[inline]
    pub const fn from_micros(us: u64) -> Self {
        Self {
            tv_sec: (us / USEC_PER_SEC) as i64,
            tv_usec: (us % USEC_PER_SEC) as i64,
        }
    }

    /// Validates `tv_sec >= 0` and `0 <= tv_usec < 1_000_000`, returning total nanoseconds.
    #[inline]
    pub const fn to_nanos_checked(&self) -> SysResult<u64> {
        if self.tv_sec < 0 || self.tv_usec < 0 || self.tv_usec >= USEC_PER_SEC as i64 {
            return Err(Errno::EINVAL);
        }
        match (self.tv_sec as u64).checked_mul(NSEC_PER_SEC) {
            Some(sec_ns) => match sec_ns.checked_add((self.tv_usec as u64) * 1_000) {
                Some(total) => Ok(total),
                None => Err(Errno::EOVERFLOW),
            },
            None => Err(Errno::EOVERFLOW),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::size_of;

    #[test]
    fn timespec_and_timeval_validation() {
        assert_eq!(size_of::<Timespec>(), 16);
        assert_eq!(size_of::<Timeval>(), 16);

        let ts = Timespec::from_nanos(2_500_000_123);
        assert_eq!(ts, Timespec::new(2, 500_000_123));
        assert_eq!(ts.to_nanos_checked(), Ok(2_500_000_123));

        assert_eq!(Timespec::new(-1, 0).to_nanos_checked(), Err(Errno::EINVAL));
        assert_eq!(Timespec::new(0, -1).to_nanos_checked(), Err(Errno::EINVAL));
        assert_eq!(
            Timespec::new(0, 1_000_000_000).to_nanos_checked(),
            Err(Errno::EINVAL)
        );

        let tv = Timeval::from_micros(3_250_000);
        assert_eq!(tv, Timeval::new(3, 250_000));
        assert_eq!(tv.to_nanos_checked(), Ok(3_250_000_000));
        assert_eq!(
            Timeval::new(0, 1_000_000).to_nanos_checked(),
            Err(Errno::EINVAL)
        );
    }
}
