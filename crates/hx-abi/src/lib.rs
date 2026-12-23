//! HeXiXi Layer 0 unified Linux ABI contracts (`Errno`, `SysResult`, and common `#[repr(C)]` types).
//!
//! This crate sits at Layer 0 of the HeXiXi architecture DAG:
//! - Zero hardware or architecture-specific dependencies.
//! - `#![forbid(unsafe_code)]` enforced at the crate boundary.
//! - Directly testable on the host via `cargo test -p hx-abi`.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

mod errno;
mod fs;
mod layout;
mod time;

pub use errno::{Errno, SysResult};
pub use fs::{
    AtFlags, IoVec, OpenFlags, SeekFrom, StatFs, AT_FDCWD, SEEK_CUR, SEEK_END, SEEK_SET, S_IFBLK,
    S_IFCHR, S_IFDIR, S_IFIFO, S_IFLNK, S_IFMT, S_IFREG, S_IFSOCK,
};
pub use layout::{
    EpollEvent, Flock, ITimerSpec, ITimerVal, PollFd, Rusage, SignalAction, Stat, Statx,
    StatxTimestamp, SysInfo, UtsName, MAP_ANONYMOUS, MAP_FIXED, MAP_FIXED_NOREPLACE, MAP_LOCKED,
    MAP_NONBLOCK, MAP_POPULATE, MAP_PRIVATE, MAP_SHARED, MAP_SHARED_VALIDATE, PROT_EXEC, PROT_NONE,
    PROT_READ, PROT_WRITE,
};
pub use time::{
    Timespec, Timeval, CLOCK_BOOTTIME, CLOCK_BOOTTIME_ALARM, CLOCK_MONOTONIC,
    CLOCK_MONOTONIC_COARSE, CLOCK_MONOTONIC_RAW, CLOCK_PROCESS_CPUTIME_ID, CLOCK_REALTIME,
    CLOCK_REALTIME_ALARM, CLOCK_REALTIME_COARSE, CLOCK_TAI, CLOCK_THREAD_CPUTIME_ID, NSEC_PER_SEC,
    USEC_PER_SEC, UTIME_NOW, UTIME_OMIT,
};
