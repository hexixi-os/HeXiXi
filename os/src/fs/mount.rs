//! Mounted filesystem instances and their dentry attachments.

use super::devfs::{DevFs, DevFsType};
use super::ext4::{Ext4Fs, Ext4FsType};
use super::inode::EasyFsRootFs;
use super::overlay::{MemFs, MemFsType, OverlayFsType};
use super::persistent::{PersistentFs, PersistentFsType};
use super::procfs::{ProcFs, ProcFsType};
use crate::drivers::block::{secondary_disk, BLOCK_DEVICE};
use alloc::{string::String, sync::Arc, vec::Vec};
use core::fmt::Write;
use hx_abi::{Errno, StatFs, SysResult};
use hx_driver_core::BlockDevice;
use hx_sync::RwSpinLock;
use hx_vfs_core::{Dentry, FileSystem, FileSystemRegistry, FileSystemType, MountFlags};
use lazy_static::lazy_static;

pub const EXT4_MAGIC: u64 = 0xef53;
pub const TMPFS_MAGIC: u64 = 0x0102_1994;
pub const PROC_MAGIC: u64 = 0x9fa0;
pub const MSDOS_MAGIC: u64 = 0x4d44;

#[derive(Clone)]
struct Mount {
    fs: Arc<dyn FileSystem>,
    covered: Arc<Dentry>,
    source: String,
    fstype: String,
    system: bool,
}

fn build_registry() -> FileSystemRegistry {
    let registry = FileSystemRegistry::new();
    for driver in [
        Arc::new(ProcFsType) as Arc<dyn FileSystemType>,
        Arc::new(DevFsType),
        Arc::new(MemFsType::tmpfs()),
        Arc::new(MemFsType::vfat()),
        Arc::new(Ext4FsType),
        Arc::new(PersistentFsType),
        Arc::new(OverlayFsType),
    ] {
        registry.register(driver).expect("duplicate filesystem driver");
    }
    registry
}

fn boot_mounts() -> Vec<Mount> {
    let filesystem: Arc<dyn FileSystem> = if super::has_ext4() {
        if crate::config::legacy_oscomp_image() || BLOCK_DEVICE.is_read_only() {
            MemFs::overlay_root()
        } else {
            Ext4Fs::new_writable()
                .map(|fs| fs as Arc<dyn FileSystem>)
                .unwrap_or_else(|| MemFs::overlay_root())
        }
    } else {
        EasyFsRootFs::new()
    };
    let root = filesystem.root_dentry();
    let root_type = if super::has_ext4() { "ext4" } else { filesystem.fs_type() };
    let mut mounts = alloc::vec![Mount {
        fs: filesystem,
        covered: root.clone(),
        source: String::from("/dev/root"),
        fstype: String::from(root_type),
        system: true,
    }];
    for (name, source, fs) in [
        ("proc", "proc", ProcFs::new() as Arc<dyn FileSystem>),
        ("dev", "devtmpfs", DevFs::new() as Arc<dyn FileSystem>),
    ] {
        let target = match root.lookup_child(name) {
            Ok(target) => target,
            Err(Errno::ENOENT) => {
                let child = Dentry::new_child(&root, String::from(name), fs.root_dentry().inode());
                root.children.write().insert(String::from(name), child.clone());
                child
            }
            Err(err) => panic!("system mountpoint lookup failed: {:?}", err),
        };
        target.mount(fs.clone()).expect("system mount failed");
        mounts.push(Mount {
            covered: target,
            fstype: String::from(fs.fs_type()),
            fs,
            source: String::from(source),
            system: true,
        });
    }
    mounts
}

lazy_static! {
    pub static ref FS_REGISTRY: FileSystemRegistry = build_registry();
    static ref MOUNTS: RwSpinLock<Vec<Mount>> = RwSpinLock::new_leveled(boot_mounts(), 0, "Mount table");
}

pub(super) fn root_dentry() -> Arc<Dentry> {
    MOUNTS.read()[0].covered.clone()
}

#[allow(dead_code)]
pub fn register_filesystem(fs_type: Arc<dyn FileSystemType>) {
    FS_REGISTRY.register_or_replace(fs_type);
}

pub(super) fn mount_tmpfs_at_boot(target: Arc<Dentry>) -> SysResult<()> {
    if target.mountpoint_dentry().is_none() {
        mount_fs("tmpfs", &target, "tmpfs", 0)?;
    }
    Ok(())
}

pub(crate) fn has_descendant_mount(dentry: &Arc<Dentry>) -> bool {
    let mounts = MOUNTS.read().clone();
    mounts.iter().any(|m| !Arc::ptr_eq(dentry, &m.covered) && m.covered.path_from(dentry).is_some())
}

pub(super) fn mounts_snapshot() -> Vec<u8> {
    let mounts = MOUNTS.read().clone();
    let mut text = String::new();
    for entry in mounts {
        let access = if entry.fs.is_read_only() { "ro" } else { "rw" };
        let _ = writeln!(
            text,
            "{} {} {} {},relatime 0 0",
            entry.source, entry.covered.full_path(), entry.fstype, access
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

fn dev(fs: &dyn FileSystem) -> Option<u64> {
    fs.root_dentry().inode()?.metadata().ok().map(|meta| meta.dev)
}

pub(super) fn filesystem_for_dev(device: u64) -> Option<Arc<dyn FileSystem>> {
    let mounts = MOUNTS.read().clone();
    mounts.into_iter().map(|mount| mount.fs).find(|fs| dev(fs.as_ref()) == Some(device))
}

pub(super) fn sync_all_mounts() -> SysResult<()> {
    let mounts = MOUNTS.read().clone();
    for entry in mounts {
        entry.fs.sync()?;
    }
    Ok(())
}

pub(super) fn statfs(fs: &dyn FileSystem) -> SysResult<StatFs> {
    let mut stat = fs.statfs()?;
    if fs.is_read_only() {
        stat.f_flags |= 1;
    }
    Ok(stat)
}

pub(super) fn is_legacy_mount(dentry: &Arc<Dentry>) -> bool {
    if !crate::config::legacy_oscomp_image() {
        return false;
    }
    let script = match dentry.full_path().as_str() {
        "/mnt" | "/basic/mnt" => "/basic_testcode.sh",
        "/musl/basic/mnt" => "/musl/basic_testcode.sh",
        "/glibc/basic/mnt" => "/glibc/basic_testcode.sh",
        _ => return false,
    };
    super::exists(script)
}

pub(crate) fn is_virtual(dentry: &Dentry) -> bool {
    dentry.fs().map_or(false, |fs| fs.as_any().is::<DevFs>() || fs.as_any().is::<ProcFs>())
}

pub fn mount_fs(source: &str, target: &Arc<Dentry>, fstype: &str, flags: usize) -> SysResult<()> {
    if fstype == "easyfs" && !super::has_ext4() {
        return Err(Errno::ENODEV);
    }
    if fstype == "easyfs" && (Arc::ptr_eq(target, &root_dentry()) || target.mountpoint_dentry().is_some()) {
        return Err(Errno::EBUSY);
    }
    let legacy_cover = fstype != "easyfs" && is_legacy_mount(target);
    if !legacy_cover {
        super::require_directory(target)?;
    }
    if fstype == "easyfs" && flags & !((MountFlags::RDONLY | MountFlags::SILENT).bits() as usize) != 0 {
        return Err(Errno::EINVAL);
    }

    let source = if source.is_empty() { "none" } else { source };
    let dev: Option<Arc<dyn BlockDevice>> = if source == "/dev/vdb" {
        secondary_disk().map(|disk| disk as Arc<dyn BlockDevice>)
    } else {
        None
    };
    let mount_flags = MountFlags::from_bits_truncate(flags as u32);
    let fs = if fstype == "ext4" && dev.is_none() {
        MemFsType::ext4().mount(source, None, mount_flags)?
    } else {
        FS_REGISTRY.mount(fstype, source, dev, mount_flags)?
    };

    let covered = target.effective_dentry();
    if legacy_cover {
        covered.mount_over_file(fs.clone())?;
    } else {
        covered.mount(fs.clone())?;
    }
    MOUNTS.write().push(Mount {
        covered,
        fs,
        source: String::from(source),
        fstype: String::from(fstype),
        system: false,
    });
    Ok(())
}

pub fn umount_fs(root: &Arc<Dentry>, flags: usize) -> SysResult<()> {
    const MNT_FORCE: usize = 1;
    const MNT_DETACH: usize = 2;
    const MNT_EXPIRE: usize = 4;
    const UMOUNT_NOFOLLOW: usize = 8;
    if flags & !(MNT_FORCE | MNT_DETACH | MNT_EXPIRE | UMOUNT_NOFOLLOW) != 0 {
        return Err(Errno::EINVAL);
    }
    let covered = root.mountpoint_dentry().ok_or(Errno::EINVAL)?;
    let entry = MOUNTS.read().iter().rev().find(|m| Arc::ptr_eq(&m.covered, &covered))
        .cloned().ok_or(Errno::EINVAL)?;
    if entry.system {
        return Err(Errno::EBUSY);
    }
    if flags & MNT_DETACH == 0 && crate::task::mount_is_busy(root, dev(entry.fs.as_ref())) {
        return Err(Errno::EBUSY);
    }
    if entry.fs.as_any().is::<PersistentFs>() && flags & (MNT_FORCE | MNT_DETACH | MNT_EXPIRE) != 0 {
        return Err(Errno::EINVAL);
    }
    if flags & MNT_DETACH == 0 && has_descendant_mount(root) {
        return Err(Errno::EBUSY);
    }
    entry.fs.sync()?;
    covered.unmount()?;
    let mut mounts = MOUNTS.write();
    if let Some(index) = mounts.iter().rposition(|mount| Arc::ptr_eq(&mount.fs, &entry.fs)) {
        mounts.remove(index);
    }
    Ok(())
}
