//! HeXiXi Layer 0 five-layer VFS and unified `PageCacheView` contracts (`docs/ARCHITECTURE.md` §3.5).
//!
//! Five layers:
//! 1. [`FileSystemType`] + [`FileSystemRegistry`] — dynamic mountable filesystem registration.
//! 2. [`FileSystem`] — mounted filesystem instance (SuperBlock).
//! 3. [`Dentry`] — hierarchical directory entry cache (`dcache`) with mountpoint traversal.
//! 4. [`Inode`] — metadata, directory operations, and [`PageCacheView`] attachment.
//! 5. [`OpenFile`] — open file description decoupled from `net`/`epoll`/`pipe` via `as_any()` + `pollable()`.
//!
//! Architectural guarantees:
//! - `#![forbid(unsafe_code)]` enforced at the crate boundary.
//! - Zero architecture-specific code; directly testable on the host via `cargo test -p hx-vfs-core`.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

mod dentry;
mod file;
mod fs;
mod inode;
mod page_cache;
mod path;
mod registry;
mod types;

#[cfg(test)]
mod tests_memfs;

pub use dentry::Dentry;
pub use file::{IoBuffering, OpenFile};
pub use fs::{FileSystem, FileSystemType};
pub use inode::Inode;
pub use page_cache::{CachedPage, CachedPageBacking, HeapPageBacking, PageCacheView};
pub use path::{resolve_lookup, resolve_parent, resolve_path, PathLookup};
pub use registry::FileSystemRegistry;
pub use types::{
    CacheAccess, CreateSpec, DirEntry, FileType, InodeMeta, MetaPatch, MountFlags, PageCacheStats,
    MAX_SYMLINK_DEPTH, NAME_MAX, PATH_MAX, RENAME_EXCHANGE, RENAME_NOREPLACE,
};
