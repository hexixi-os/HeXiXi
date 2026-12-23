use core::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign, Not};

use crate::{Errno, SysResult};

/// Special dirfd denoting current working directory in `*at()` syscalls.
pub const AT_FDCWD: isize = -100;

/// `lseek` whence constants.
pub const SEEK_SET: u32 = 0;
pub const SEEK_CUR: u32 = 1;
pub const SEEK_END: u32 = 2;

/// Inode file type mask and mode bits (`stat.st_mode`).
pub const S_IFMT: u32 = 0o170000;
pub const S_IFIFO: u32 = 0o010000;
pub const S_IFCHR: u32 = 0o020000;
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFBLK: u32 = 0o060000;
pub const S_IFREG: u32 = 0o100000;
pub const S_IFLNK: u32 = 0o120000;
pub const S_IFSOCK: u32 = 0o140000;

/// Linux `openat` flags (`asm-generic/fcntl.h`, shared by RV64 and LA64).
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct OpenFlags(u32);

impl OpenFlags {
    pub const RDONLY: Self = Self(0);
    pub const WRONLY: Self = Self(0o1);
    pub const RDWR: Self = Self(0o2);
    pub const ACCMODE: Self = Self(0o3);
    pub const CREAT: Self = Self(0o100);
    pub const EXCL: Self = Self(0o200);
    pub const NOCTTY: Self = Self(0o400);
    pub const TRUNC: Self = Self(0o1000);
    pub const APPEND: Self = Self(0o2000);
    pub const NONBLOCK: Self = Self(0o4000);
    pub const DSYNC: Self = Self(0o10000);
    pub const ASYNC: Self = Self(0o20000);
    pub const DIRECT: Self = Self(0o40000);
    pub const LARGEFILE: Self = Self(0o100000);
    pub const DIRECTORY: Self = Self(0o200000);
    pub const NOFOLLOW: Self = Self(0o400000);
    pub const NOATIME: Self = Self(0o1000000);
    pub const CLOEXEC: Self = Self(0o2000000);
    pub const SYNC: Self = Self(0o4010000);
    pub const PATH: Self = Self(0o10000000);
    pub const TMPFILE_BIT: Self = Self(0o20000000);
    pub const TMPFILE: Self = Self(Self::TMPFILE_BIT.0 | Self::DIRECTORY.0);

    #[inline]
    pub const fn empty() -> Self {
        Self(0)
    }

    #[inline]
    pub const fn from_bits_retain(bits: u32) -> Self {
        Self(bits)
    }

    #[inline]
    pub const fn bits(self) -> u32 {
        self.0
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Returns `(readable, writable)` according to POSIX access mode and `O_PATH`.
    #[inline]
    pub const fn read_write(self) -> SysResult<(bool, bool)> {
        if self.contains(Self::PATH) {
            return Ok((false, false));
        }
        match self.0 & Self::ACCMODE.0 {
            0 => Ok((true, false)),
            1 => Ok((false, true)),
            2 => Ok((true, true)),
            _ => Err(Errno::EINVAL),
        }
    }
}

impl BitOr for OpenFlags {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for OpenFlags {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for OpenFlags {
    type Output = Self;
    #[inline]
    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for OpenFlags {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

impl Not for OpenFlags {
    type Output = Self;
    #[inline]
    fn not(self) -> Self::Output {
        Self(!self.0)
    }
}

/// Linux `AT_*` flags for `*at()` syscalls.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct AtFlags(u32);

impl AtFlags {
    pub const SYMLINK_NOFOLLOW: Self = Self(0x100);
    pub const REMOVEDIR: Self = Self(0x200);
    pub const EACCESS: Self = Self(0x200);
    pub const SYMLINK_FOLLOW: Self = Self(0x400);
    pub const NO_AUTOMOUNT: Self = Self(0x800);
    pub const EMPTY_PATH: Self = Self(0x1000);
    pub const STATX_SYNC_TYPE: Self = Self(0x6000);

    #[inline]
    pub const fn empty() -> Self {
        Self(0)
    }

    #[inline]
    pub const fn from_bits_retain(bits: u32) -> Self {
        Self(bits)
    }

    /// Validate a register-sized flag argument before narrowing it to its ABI width.
    pub const fn from_user_bits(bits: usize, allowed: Self) -> Option<Self> {
        if bits & !(allowed.0 as usize) == 0 {
            Some(Self(bits as u32))
        } else {
            None
        }
    }

    #[inline]
    pub const fn bits(self) -> u32 {
        self.0
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

impl BitOr for AtFlags {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

/// Typed `lseek` cursor movement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekFrom {
    Start(u64),
    End(i64),
    Current(i64),
}

impl SeekFrom {
    pub const fn from_raw(whence: u32, offset: i64) -> SysResult<Self> {
        match whence {
            SEEK_SET => {
                if offset < 0 {
                    Err(Errno::EINVAL)
                } else {
                    Ok(Self::Start(offset as u64))
                }
            }
            SEEK_CUR => Ok(Self::Current(offset)),
            SEEK_END => Ok(Self::End(offset)),
            _ => Err(Errno::EINVAL),
        }
    }
}

/// C ABI `struct iovec` used by `readv`/`writev`/`preadv`/`pwritev`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IoVec {
    pub iov_base: usize,
    pub iov_len: usize,
}

/// 64-bit Linux `struct statfs` (`asm-generic/statfs.h`, 120 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatFs {
    pub f_type: i64,
    pub f_bsize: i64,
    pub f_blocks: u64,
    pub f_bfree: u64,
    pub f_bavail: u64,
    pub f_files: u64,
    pub f_ffree: u64,
    pub f_fsid: [i32; 2],
    pub f_namelen: i64,
    pub f_frsize: i64,
    pub f_flags: i64,
    pub f_spare: [i64; 4],
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, size_of};

    #[test]
    fn open_flags_access_modes() {
        assert_eq!(OpenFlags::RDONLY.read_write(), Ok((true, false)));
        assert_eq!(OpenFlags::WRONLY.read_write(), Ok((false, true)));
        assert_eq!(OpenFlags::RDWR.read_write(), Ok((true, true)));
        assert_eq!(
            (OpenFlags::RDWR | OpenFlags::PATH).read_write(),
            Ok((false, false))
        );
        assert_eq!(
            OpenFlags::from_bits_retain(3).read_write(),
            Err(Errno::EINVAL)
        );
    }

    #[test]
    fn seek_from_validation() {
        assert_eq!(SeekFrom::from_raw(SEEK_SET, 0), Ok(SeekFrom::Start(0)));
        assert_eq!(SeekFrom::from_raw(SEEK_SET, -1), Err(Errno::EINVAL));
        assert_eq!(SeekFrom::from_raw(SEEK_CUR, -8), Ok(SeekFrom::Current(-8)));
        assert_eq!(SeekFrom::from_raw(SEEK_END, 16), Ok(SeekFrom::End(16)));
        assert_eq!(SeekFrom::from_raw(99, 0), Err(Errno::EINVAL));
    }

    #[test]
    fn c_struct_layouts_match_64bit_linux() {
        assert_eq!(size_of::<StatFs>(), 120);
        assert_eq!(align_of::<StatFs>(), 8);
        assert_eq!(size_of::<IoVec>(), 2 * size_of::<usize>());
    }
}
