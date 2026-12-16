use alloc::string::String;
use hx_abi::{
    Timespec, S_IFBLK, S_IFCHR, S_IFDIR, S_IFIFO, S_IFLNK, S_IFMT, S_IFREG, S_IFSOCK,
};

/// Maximum symlink indirection depth before returning `Errno::ELOOP`.
pub const MAX_SYMLINK_DEPTH: usize = 40;

/// Maximum single path component length in bytes.
pub const NAME_MAX: usize = 255;

/// Maximum resolved path length in bytes.
pub const PATH_MAX: usize = 4096;

pub const RENAME_NOREPLACE: u32 = 1;
pub const RENAME_EXCHANGE: u32 = 2;

bitflags::bitflags! {
    /// Linux `mount(2)` flags (`docs/ARCHITECTURE.md` §3.5).
    #[derive(Default)]
    pub struct MountFlags: u32 {
        const RDONLY      = 1 << 0;
        const NOSUID      = 1 << 1;
        const NODEV       = 1 << 2;
        const NOEXEC      = 1 << 3;
        const SYNCHRONOUS = 1 << 4;
        const REMOUNT     = 1 << 5;
        const MANDLOCK    = 1 << 6;
        const DIRSYNC     = 1 << 7;
        const NOATIME     = 1 << 10;
        const NODIRATIME  = 1 << 11;
        const BIND        = 1 << 12;
        const MOVE        = 1 << 13;
        const SILENT      = 1 << 15;
        const RELATIME    = 1 << 21;
    }
}

/// POSIX inode kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileType {
    Regular,
    Directory,
    Symlink,
    CharDevice,
    BlockDevice,
    Fifo,
    Socket,
}

/// Type, permissions, ownership and device numbers for a new inode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CreateSpec {
    pub kind: FileType,
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub rdev: (u32, u32),
}

impl CreateSpec {
    pub const fn new(kind: FileType, mode: u16) -> Self {
        Self { kind, mode, uid: 0, gid: 0, rdev: (0, 0) }
    }
}

impl FileType {
    /// Converts `FileType` to the `S_IFMT` bits of `st_mode`.
    #[inline]
    pub const fn mode_bits(self) -> u16 {
        match self {
            Self::Regular => S_IFREG as u16,
            Self::Directory => S_IFDIR as u16,
            Self::Symlink => S_IFLNK as u16,
            Self::CharDevice => S_IFCHR as u16,
            Self::BlockDevice => S_IFBLK as u16,
            Self::Fifo => S_IFIFO as u16,
            Self::Socket => S_IFSOCK as u16,
        }
    }

    /// Parses the `S_IFMT` bits of `st_mode` into a [`FileType`].
    #[inline]
    pub const fn from_mode(mode: u16) -> Option<Self> {
        match (mode as u32) & S_IFMT {
            S_IFREG => Some(Self::Regular),
            S_IFDIR => Some(Self::Directory),
            S_IFLNK => Some(Self::Symlink),
            S_IFCHR => Some(Self::CharDevice),
            S_IFBLK => Some(Self::BlockDevice),
            S_IFIFO => Some(Self::Fifo),
            S_IFSOCK => Some(Self::Socket),
            _ => None,
        }
    }

    /// Returns the Linux `getdents64` `d_type` value.
    #[inline]
    pub const fn d_type(self) -> u8 {
        match self {
            Self::Fifo => 1,        // DT_FIFO
            Self::CharDevice => 2,  // DT_CHR
            Self::Directory => 4,   // DT_DIR
            Self::BlockDevice => 6, // DT_BLK
            Self::Regular => 8,     // DT_REG
            Self::Symlink => 10,    // DT_LNK
            Self::Socket => 12,     // DT_SOCK
        }
    }

    /// Returns HeXiXi's internal directory entry type code (`1=reg, 2=dir, 3=chr, 4=blk, 5=fifo, 6=sock, 7=lnk`).
    #[inline]
    pub const fn ext4_file_type(self) -> u8 {
        match self {
            Self::Regular => 1,
            Self::Directory => 2,
            Self::CharDevice => 3,
            Self::BlockDevice => 4,
            Self::Fifo => 5,
            Self::Socket => 6,
            Self::Symlink => 7,
        }
    }
}

/// Complete inode metadata returned by [`crate::Inode::metadata`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InodeMeta {
    pub ino: u64,
    pub dev: u64,
    pub kind: FileType,
    /// Full `st_mode` (file type bits + 12 permission/special bits).
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub nlink: u32,
    pub rdev: (u32, u32),
    pub atime: Timespec,
    pub mtime: Timespec,
    pub ctime: Timespec,
    pub blksize: u32,
    pub blocks: u64,
}

impl InodeMeta {
    /// Creates metadata with sensible POSIX defaults for `kind` and permission `perm`.
    pub fn new(ino: u64, dev: u64, kind: FileType, perm: u16) -> Self {
        Self {
            ino,
            dev,
            kind,
            mode: kind.mode_bits() | (perm & 0o7777),
            uid: 0,
            gid: 0,
            size: 0,
            nlink: if kind == FileType::Directory { 2 } else { 1 },
            rdev: (0, 0),
            atime: Timespec::default(),
            mtime: Timespec::default(),
            ctime: Timespec::default(),
            blksize: 4096,
            blocks: 0,
        }
    }
}

/// Partial metadata update applied by [`crate::Inode::set_metadata`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MetaPatch {
    pub mode: Option<u16>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub atime: Option<Timespec>,
    pub mtime: Option<Timespec>,
    pub size: Option<u64>,
    /// Ownership changes strip executable set-ID privileges under the inode lock.
    pub clear_setid: bool,
}

impl MetaPatch {
    pub fn updated_mode(&self, old_mode: u16, kind: FileType) -> u16 {
        const S_ISUID: u16 = 0o4000;
        const S_ISGID: u16 = 0o2000;
        const S_IXGRP: u16 = 0o0010;
        let mut mode = self.mode.map_or(old_mode, |perm| (old_mode & !0o7777) | (perm & 0o7777));
        if self.clear_setid && kind == FileType::Regular {
            mode &= !S_ISUID;
            if mode & S_IXGRP != 0 {
                mode &= !S_ISGID;
            }
        }
        mode
    }
}

/// Single directory entry returned by [`crate::Inode::readdir`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub ino: u64,
    pub kind: FileType,
}

/// Access pattern hint passed to [`crate::PageCacheView::get_or_load_page`].
///
/// Directly preserves HeXiXi's `lru` / `adaptive` / `none` scan-resistance semantics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheAccess {
    /// Demand-paged `mmap` or ELF fault (never bypasses page allocation).
    Fault,
    /// Buffered `read`/`pread` access with sequential-stream detection hints.
    Read {
        sequential: bool,
        continuing_page: bool,
    },
    /// Buffered write path intending to dirty the page.
    Write,
}

impl CacheAccess {
    #[inline]
    pub const fn read() -> Self {
        Self::Read {
            sequential: false,
            continuing_page: false,
        }
    }
}

/// Snapshot of page cache statistics exposed via `/proc/page_cache`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PageCacheStats {
    pub hits: usize,
    pub misses: usize,
    pub evictions: usize,
    pub bypasses: usize,
    pub refaults: usize,
    pub resident_pages: usize,
    pub pinned_pages: usize,
    pub history_entries: usize,
}
