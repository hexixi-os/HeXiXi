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
mod time;

pub use errno::{Errno, SysResult};
pub use fs::{
    AtFlags, IoVec, OpenFlags, SeekFrom, StatFs, AT_FDCWD, SEEK_CUR, SEEK_END, SEEK_SET, S_IFBLK,
    S_IFCHR, S_IFDIR, S_IFIFO, S_IFLNK, S_IFMT, S_IFREG, S_IFSOCK,
};
pub use time::{
    Timespec, Timeval, CLOCK_BOOTTIME, CLOCK_MONOTONIC, CLOCK_MONOTONIC_COARSE,
    CLOCK_MONOTONIC_RAW, CLOCK_PROCESS_CPUTIME_ID, CLOCK_REALTIME, CLOCK_REALTIME_COARSE,
    CLOCK_THREAD_CPUTIME_ID, NSEC_PER_SEC, USEC_PER_SEC, UTIME_NOW, UTIME_OMIT,
};
