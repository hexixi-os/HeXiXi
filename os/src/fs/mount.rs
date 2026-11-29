//! Dynamic VFS mount table and [`FileSystemRegistry`] (`docs/ARCHITECTURE.md` §3.5).
//!
//! Replaces the closed `enum MountBackend` and legacy exclusive cells with:
//! - [`FS_REGISTRY`]: dynamic [`hx_vfs_core::FileSystemRegistry`] allowing any [`FileSystemType`]
//!   (`ext4`, `tmpfs`, `proc`, `devtmpfs`, `easyfs`, `overlay`, or PR-30 writable EXT4) to register
//!   at boot or runtime.
//! - `MOUNTS`: Level 0 [`hx_sync::RwSpinLock`] storing `Arc<dyn KernelFs>` mount instances.

use hx_abi::SysResult;
use super::vfs::{
    into_kernel_fs, DevFsType, DevVfs, KernelFs, MemFsType, MemMountFs, PersistentFsType,
    ProcFsType, ProcVfs, RootOverlayFs, RootOverlayFsType,
};
use crate::drivers::block::secondary_disk;
use alloc::{string::String, sync::Arc, vec::Vec};
use core::fmt::Write;
use core::sync::atomic::{AtomicUsize, Ordering};
use hx_abi::Errno;
use hx_driver_core::BlockDevice;
use hx_sync::RwSpinLock;
use hx_vfs_core::{FileSystemRegistry, FileSystemType, MountFlags};
use lazy_static::lazy_static;

pub const EXT4_MAGIC: u64 = 0xef53;
pub const TMPFS_MAGIC: u64 = 0x0102_1994;
pub const PROC_MAGIC: u64 = 0x9fa0;
pub const MSDOS_MAGIC: u64 = 0x4d44;

static NEXT_MOUNT_ID: AtomicUsize = AtomicUsize::new(1);

fn next_mount_id() -> usize {
    NEXT_MOUNT_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone)]
pub(super) struct MountEntry {
    pub id: usize,
    pub source: String,
    pub target: String,
    pub fstype: String,
    pub fs: Arc<dyn KernelFs>,
    pub system: bool,
}

impl MountEntry {
    pub fn magic(&self) -> u64 {
        self.fs.magic()
    }
}

fn build_registry() -> FileSystemRegistry {
    let registry = FileSystemRegistry::new();
    let _ = registry.register(Arc::new(ProcFsType));
    let _ = registry.register(Arc::new(DevFsType));
    let _ = registry.register(Arc::new(MemFsType::tmpfs()));
    let _ = registry.register(Arc::new(MemFsType::vfat()));
    let _ = registry.register(Arc::new(MemFsType::ext4()));
    let _ = registry.register(Arc::new(PersistentFsType));
    let _ = registry.register(Arc::new(RootOverlayFsType));
    registry
}

fn default_mounts() -> Vec<MountEntry> {
    let mut mounts = Vec::new();
    if super::has_ext4() {
        mounts.push(MountEntry {
            id: next_mount_id(),
            source: String::from("/dev/root"),
            target: String::new(),
            fstype: String::from("ext4"),
            fs: RootOverlayFs::new(),
            system: true,
        });
    }
    mounts.push(MountEntry {
        id: next_mount_id(),
        source: String::from("proc"),
        target: String::from("proc"),
        fstype: String::from("proc"),
        fs: ProcVfs::new(),
        system: true,
    });
    mounts.push(MountEntry {
        id: next_mount_id(),
        source: String::from("devtmpfs"),
        target: String::from("dev"),
        fstype: String::from("devtmpfs"),
        fs: DevVfs::new(),
        system: true,
    });
    mounts
}

lazy_static! {
    /// Dynamic registry of mountable filesystem drivers (`FileSystemType`).
    pub static ref FS_REGISTRY: FileSystemRegistry = build_registry();
    /// Level 0 mount table protected by `RwSpinLock`.
    static ref MOUNTS: RwSpinLock<Vec<MountEntry>> = RwSpinLock::new(default_mounts());
}

/// Registers an additional or overriding [`FileSystemType`] dynamically (e.g. PR-30 writable EXT4).
#[allow(dead_code)]
pub fn register_filesystem(fs_type: Arc<dyn FileSystemType>) {
    FS_REGISTRY.register_or_replace(fs_type);
}

fn split_mount_target<'a>(path: &'a str, target: &str) -> Option<&'a str> {
    if target.is_empty() {
        Some(path)
    } else if path == target {
        Some("")
    } else {
        path.strip_prefix(target)
            .and_then(|rest| rest.strip_prefix('/'))
    }
}

pub(super) fn resolve_mount(path: &str) -> Option<(MountEntry, &str)> {
    let mounts = MOUNTS.read();
    let mut best: Option<(usize, &MountEntry, &str)> = None;
    for (index, entry) in mounts.iter().enumerate() {
        if let Some(rel) = split_mount_target(path, &entry.target) {
            let replace = match best {
                None => true,
                Some((best_idx, best_entry, _)) => {
                    entry.target.len() > best_entry.target.len()
                        || (entry.target.len() == best_entry.target.len() && index > best_idx)
                }
            };
            if replace {
                best = Some((index, entry, rel));
            }
        }
    }
    best.map(|(_, entry, rel)| (entry.clone(), rel))
}

pub(super) fn is_mount_point(path: &str) -> bool {
    MOUNTS.read().iter().any(|entry| entry.target == path)
}

pub(super) fn has_descendant_mount(path: &str) -> bool {
    MOUNTS.read().iter().any(|entry| {
        entry
            .target
            .strip_prefix(path)
            .map_or(false, |remaining| remaining.starts_with('/'))
    })
}

pub(super) fn mount_tmpfs_at_boot(target: &str) {
    if is_mount_point(target) {
        return;
    }
    if let Ok(fs) = MemMountFs::new("tmpfs", target, TMPFS_MAGIC) {
        MOUNTS.write().push(MountEntry {
            id: next_mount_id(),
            source: String::from("tmpfs"),
            target: String::from(target),
            fstype: String::from("tmpfs"),
            fs,
            system: false,
        });
    }
}

pub(super) fn child_mounts(dir: &str) -> Vec<(String, u32)> {
    let mounts = MOUNTS.read();
    let mut out: Vec<(String, u32)> = Vec::new();
    for entry in mounts.iter() {
        let child = if dir.is_empty() {
            (!entry.target.is_empty() && !entry.target.contains('/'))
                .then_some(entry.target.as_str())
        } else {
            entry
                .target
                .strip_prefix(dir)
                .and_then(|rest| rest.strip_prefix('/'))
                .filter(|rest| !rest.is_empty() && !rest.contains('/'))
        };
        if let Some(name) = child {
            let ino = entry.fs.root_ino();
            if let Some(existing) = out.iter_mut().find(|(existing, _)| existing == name) {
                existing.1 = ino;
            } else {
                out.push((String::from(name), ino));
            }
        }
    }
    out
}

pub(super) fn mounts_snapshot() -> Vec<u8> {
    let mounts = MOUNTS.read();
    let mut text = String::new();
    for entry in mounts.iter() {
        let target = if entry.target.is_empty() {
            String::from("/")
        } else {
            alloc::format!("/{}", entry.target)
        };
        let access = if entry.fs.is_read_only() { "ro" } else { "rw" };
        let _ = writeln!(
            text,
            "{} {} {} {},relatime 0 0",
            entry.source, target, entry.fstype, access
        );
    }
    text.into_bytes()
}

pub(super) fn filesystems_snapshot() -> Vec<u8> {
    let mut text = String::new();
    for (name, requires_dev) in FS_REGISTRY.registered_filesystems() {
        if requires_dev {
            let _ = writeln!(text, "\t{}", name);
        } else {
            let _ = writeln!(text, "nodev\t{}", name);
        }
    }
    text.into_bytes()
}

pub(super) fn magic_for_dev(dev: u64) -> Option<u64> {
    MOUNTS.read().iter().find_map(|entry| {
        if entry.fs.dev_id() == Some(dev) {
            Some(entry.fs.magic())
        } else {
            None
        }
    })
}

pub(super) fn sync_all_mounts() -> SysResult<()> {
    let list: Vec<Arc<dyn KernelFs>> = MOUNTS.read().iter().map(|e| Arc::clone(&e.fs)).collect();
    for fs in list {
        fs.sync()?;
    }
    Ok(())
}

pub fn mount_fs(source: &str, target: &str, fstype: &str, flags: usize) -> SysResult<()> {
    if !super::has_ext4() {
        return if fstype == "easyfs" { Err(Errno::ENODEV) } else { Ok(()) };
    }
    if fstype == "easyfs" && (target.is_empty() || is_mount_point(target)) {
        return Err(Errno::EBUSY);
    }
    if fstype == "easyfs"
        || !(crate::config::legacy_oscomp_image() && super::is_legacy_basic_mnt(target))
    {
        super::require_directory(target)?;
    }
    let source = if source.is_empty() { "none" } else { source };
    let mount_flags = if fstype == "easyfs" {
        const MS_RDONLY: usize = 1;
        const MS_SILENT: usize = 1 << 15;
        if flags & !(MS_RDONLY | MS_SILENT) != 0 {
            return Err(Errno::EINVAL);
        }
        MountFlags::from_bits_truncate(flags as u32)
    } else {
        MountFlags::from_bits_truncate(flags as u32)
    };
    let dev: Option<Arc<dyn BlockDevice>> = if source == "/dev/vdb" {
        secondary_disk().map(|d| d as Arc<dyn BlockDevice>)
    } else {
        None
    };

    let mounted = FS_REGISTRY
        .mount(fstype, source, dev, mount_flags)
        ?;
    let fs = into_kernel_fs(mounted);
    fs.bind_mount_target(target);

    MOUNTS.write().push(MountEntry {
        id: next_mount_id(),
        source: String::from(source),
        target: String::from(target),
        fstype: String::from(fstype),
        fs,
        system: false,
    });
    Ok(())
}

pub fn umount_fs(target: &str, flags: usize) -> SysResult<()> {
    const MNT_FORCE: usize = 1;
    const MNT_DETACH: usize = 2;
    const MNT_EXPIRE: usize = 4;
    const UMOUNT_NOFOLLOW: usize = 8;
    if flags & !(MNT_FORCE | MNT_DETACH | MNT_EXPIRE | UMOUNT_NOFOLLOW) != 0 {
        return Err(Errno::EINVAL);
    }
    if !super::has_ext4() {
        return Ok(());
    }
    let candidate = {
        let mounts = MOUNTS.read();
        mounts
            .iter()
            .enumerate()
            .rev()
            .find(|(_, entry)| entry.target == target)
            .map(|(index, entry)| (index, entry.clone()))
    };
    let (index, entry) = match candidate {
        Some(found) => found,
        None => {
            if !(crate::config::legacy_oscomp_image() && super::is_legacy_basic_mnt(target)) {
                super::require_directory(target)?;
            }
            return Err(Errno::EINVAL); // EINVAL: not mounted
        }
    };
    if entry.system {
        return Err(Errno::EBUSY); // EBUSY
    }
    let dev = entry.fs.dev_id();
    if flags & MNT_DETACH == 0 && crate::task::mount_is_busy(target, dev) {
        return Err(Errno::EBUSY); // EBUSY
    }
    if entry.fs.disallow_force_umount() {
        if flags & (MNT_FORCE | MNT_DETACH | MNT_EXPIRE) != 0 {
            return Err(Errno::EINVAL);
        }
        if has_descendant_mount(target) {
            return Err(Errno::EBUSY);
        }
        entry.fs.sync()?;
    }
    let removed = {
        let mut mounts = MOUNTS.write();
        if index < mounts.len() && mounts[index].id == entry.id {
            Some(mounts.remove(index))
        } else {
            None
        }
    };
    if let Some(removed_entry) = removed {
        let _ = removed_entry.fs.unmount();
    }
    Ok(())
}
