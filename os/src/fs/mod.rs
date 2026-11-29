//! VFS facade module delegating namespace operations through the dynamic
//! [`hx_vfs_core::FileSystemRegistry`] and [`vfs::KernelFs`] dispatch layer.

mod devfs;
mod directory;
mod executable;
pub mod ext4;
mod file;
mod inode;
pub mod mount;
pub(crate) mod overlay;
pub(crate) mod page_cache;
mod path;
mod persistent;
mod pipe;
mod procfs;
pub mod random;
mod stdio;
mod symlink;
mod vfs;

use hx_abi::Errno;
use hx_abi::SysResult;
pub(crate) use devfs::DEV_DEVICE;
use directory::DirectoryIdentity;
pub use directory::{DirectoryFile, DirectoryLocation};
pub use executable::{open_executable, Executable};
pub use file::{as_pipe, File, PathFile};
pub use inode::{list_apps, mark_unlinked, open_file, root_names};
pub use hx_abi::OpenFlags;
use mount::{
    child_mounts, filesystems_snapshot, is_mount_point, magic_for_dev, mount_tmpfs_at_boot,
    mounts_snapshot, resolve_mount, sync_all_mounts, EXT4_MAGIC,
};
use overlay::{overlay_symlink, OVERLAY_DEVICE};
use path::{is_legacy_basic_mnt, lower_dir_has_entries, require_parent_directories};
pub use path::{
    directory_is_live, is_root_path, require_directory, resolve_from, resolve_path,
    resolve_path_with,
};
pub(crate) use path::resolve_from_in_root;
pub(crate) use pipe::SuspendedPipeIo;
pub use pipe::{make_pipe_with_flags, Pipe};
pub use stdio::{Stdin, Stdout};
use vfs::open_directory;

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use lazy_static::*;

const PAGE_CACHE_PATH: &str = "proc/page_cache";

lazy_static! {
    /// 启动探测到的 EXT4 根文件系统（只读）
    pub static ref EXT4: Option<Arc<ext4::Ext4Fs>> = ext4::Ext4Fs::new().map(Arc::new);
}

pub fn has_ext4() -> bool {
    EXT4.is_some()
}

pub fn path_is_directory(name: &str) -> SysResult<bool> {
    if is_root_path(name) {
        return Ok(true);
    }
    if let Some((mount, rel)) = resolve_mount(name) {
        return mount.fs.path_is_directory(rel);
    }
    open_file(name, OpenFlags::RDONLY).map(|_| false).ok_or(Errno::ENOENT)
}

pub fn working_directory(name: &str) -> SysResult<DirectoryLocation> {
    let identity = if let Some((mount, rel)) = resolve_mount(name) {
        mount.fs.working_directory(name, rel)?
    } else {
        // easy-fs only remembers a cwd string in its flat namespace.
        DirectoryIdentity::Permanent
    };
    Ok(DirectoryLocation::new(name, identity))
}

/// 打开文件供 stat/faccessat/xattr 元数据查询使用（对 FIFO / S_IFSOCK 不阻塞且不返回 ENXIO）
pub fn open_for_stat(name: &str) -> SysResult<Arc<dyn File + Send + Sync>> {
    if let Some((mount, rel)) = resolve_mount(name) {
        return mount.fs.open_for_stat(name, rel);
    }
    open_dyn_with_status(name, OpenFlags::RDONLY, 0o644, 0)
}

/// 打开文件并返回统一的 File 对象（供系统调用使用）
pub fn open_dyn(name: &str, flags: OpenFlags) -> SysResult<Arc<dyn File + Send + Sync>> {
    open_dyn_with_mode(name, flags, 0o644)
}

pub fn open_dyn_with_mode(
    name: &str,
    flags: OpenFlags,
    permissions: u16,
) -> SysResult<Arc<dyn File + Send + Sync>> {
    open_dyn_with_status(name, flags, permissions, 0)
}

pub fn open_dyn_with_status(
    name: &str,
    flags: OpenFlags,
    permissions: u16,
    status: u32,
) -> SysResult<Arc<dyn File + Send + Sync>> {
    let create = flags.contains(OpenFlags::CREAT);
    let exclusive = flags.contains(OpenFlags::CREAT | OpenFlags::EXCL);
    let directory = flags.contains(OpenFlags::DIRECTORY);

    if flags.contains(OpenFlags::TMPFILE) {
        if !flags.intersects(OpenFlags::WRONLY | OpenFlags::RDWR) || create {
            return Err(Errno::EINVAL);
        }
        require_directory(name)?;
        if !has_ext4() {
            return Err(Errno::EOPNOTSUPP);
        }
        let (mount, _) = resolve_mount(name).ok_or(Errno::EOPNOTSUPP)?;
        return mount.fs.open_tmpfile(permissions, flags, status);
    }

    if let Some((mount, rel)) = resolve_mount(name) {
        return mount.fs.open_file(name, rel, flags, permissions, status);
    }

    if is_root_path(name) {
        return open_directory(name, flags, DirectoryIdentity::Permanent, status);
    }

    let file_exists = || open_file(name, OpenFlags::RDONLY).is_some();
    if directory {
        return Err(if file_exists() { Errno::ENOTDIR } else { Errno::ENOENT });
    }
    if exclusive && file_exists() {
        return Err(Errno::EEXIST);
    }
    open_file(name, flags)
        .map(|i| i as Arc<dyn File + Send + Sync>)
        .ok_or(Errno::ENOENT)
}

pub fn exists(name: &str) -> bool {
    path_is_directory(name).is_ok() || virtual_file(name).is_some()
}

pub fn find_symlink(name: &str) -> SysResult<Option<Arc<dyn File + Send + Sync>>> {
    if let Some((mount, rel)) = resolve_mount(name) {
        return mount.fs.find_symlink(rel);
    }
    Ok(None)
}

pub fn symlink(name: &str, target: Vec<u8>) -> SysResult<()> {
    if target.is_empty() {
        return Err(Errno::ENOENT);
    }
    if !has_ext4() {
        return Err(Errno::EOPNOTSUPP);
    }
    let (mount, rel) = resolve_mount(name).ok_or(Errno::EOPNOTSUPP)?;
    mount.fs.symlink(name, rel, target)
}

pub fn init_runtime_dirs() {
    if !has_ext4() {
        return;
    }
    mount_tmpfs_at_boot("dev/shm");
    for name in ["tmp", "var", "var/tmp"] {
        if let Ok(path) = resolve_from(name, "", true) {
            let mode = if name == "var" { 0o755 } else { 0o1777 };
            let _ = mkdir(&path, mode);
        }
    }
    for name in ["tmp", "var/tmp"] {
        if let Ok(path) = resolve_from(name, "", true) {
            if !path.is_empty() && !lower_dir_has_entries(&path) {
                mount_tmpfs_at_boot(&path);
            }
        }
    }
    let has_lib = exists("lib");
    let has_lib64 = exists("lib64");
    if has_lib && !has_lib64 {
        let _ = overlay_symlink("lib64", Vec::from(&b"/lib"[..]));
    } else if has_lib64 && !has_lib {
        let _ = overlay_symlink("lib", Vec::from(&b"/lib64"[..]));
    }
}

pub fn mkdir(name: &str, permissions: u16) -> SysResult<()> {
    if let Some((mount, rel)) = resolve_mount(name) {
        return mount.fs.mkdir(name, rel, permissions);
    }
    // easy-fs 本身只有扁平目录，保留模拟实现。
    open_file(name, OpenFlags::CREAT | OpenFlags::RDONLY)
        .map(|_| ())
        .ok_or(Errno::EPERM)
}

pub fn mknod_path(name: &str, mode: u16, rdev: (u32, u32)) -> SysResult<()> {
    if !has_ext4() {
        return Err(Errno::EOPNOTSUPP);
    }
    let ftype = mode & 0o170000;
    if !matches!(ftype, 0 | 0o100000 | 0o010000 | 0o020000 | 0o060000 | 0o140000) {
        return Err(Errno::EINVAL);
    }
    let (mount, rel) = resolve_mount(name).ok_or(Errno::EOPNOTSUPP)?;
    mount.fs.mknod(name, rel, mode, rdev)
}

pub fn link_path(old: &str, new: &str) -> SysResult<()> {
    if !has_ext4() {
        return Err(Errno::EOPNOTSUPP);
    }
    if is_root_path(old) || is_root_path(new) {
        return Err(Errno::EPERM);
    }
    require_parent_directories(old)?;
    require_parent_directories(new)?;
    let (old_mount, old_rel) = resolve_mount(old).ok_or(Errno::EXDEV)?;
    let (new_mount, new_rel) = resolve_mount(new).ok_or(Errno::EXDEV)?;
    if old_mount.id != new_mount.id {
        return Err(Errno::EXDEV); // EXDEV
    }
    if exists(new) || find_symlink(new)?.is_some() {
        return Err(Errno::EEXIST); // EEXIST
    }
    old_mount.fs.link(old, old_rel, new, new_rel)
}

pub fn xattr_path_op(
    name: &str,
    follow: bool,
    attr: &str,
    set_val: Option<(&[u8], usize)>,
    remove: bool,
) -> SysResult<Vec<u8>> {
    if !follow {
        if let Some(link) = find_symlink(name)? {
            return link.xattr_op(attr, set_val, remove);
        }
    }
    if set_val.is_some() || remove {
        if let Some((mount, rel)) = resolve_mount(name) {
            mount.fs.copy_up_for_meta(name, rel)?;
        }
    }
    open_for_stat(name)?.xattr_op(attr, set_val, remove)
}

pub fn set_path_timestamps(
    name: &str,
    follow: bool,
    atime: Option<(i64, i64)>,
    mtime: Option<(i64, i64)>,
) -> SysResult<()> {
    if !follow {
        if find_symlink(name)?.is_some() {
            return Ok(());
        }
    }
    if let Some((mount, rel)) = resolve_mount(name) {
        mount.fs.copy_up_for_meta(name, rel)?;
    }
    let rc = open_for_stat(name)?.set_timestamps(atime, mtime);
    if rc < 0 {
        Err(Errno::from_ret(rc).unwrap_err())
    } else {
        Ok(())
    }
}

pub fn unlink(name: &str, remove_directory: bool) -> SysResult<()> {
    if is_root_path(name) || is_mount_point(name) {
        return Err(if remove_directory { Errno::EBUSY } else { Errno::EISDIR });
    }
    if let Some((mount, rel)) = resolve_mount(name) {
        return mount.fs.unlink(name, rel, remove_directory);
    }
    if remove_directory {
        return Err(Errno::ENOTDIR);
    }
    if !exists(name) {
        return Err(Errno::ENOENT);
    }
    mark_unlinked(name);
    Ok(())
}

pub fn rename_overlay(old: &str, new: &str, no_replace: bool) -> SysResult<()> {
    if !has_ext4() {
        return Err(Errno::EXDEV);
    }
    if [old, new]
        .iter()
        .any(|path| is_root_path(path) || is_mount_point(path))
    {
        return Err(Errno::EBUSY);
    }
    if path::is_virtual_namespace(old) || path::is_virtual_namespace(new) {
        return Err(Errno::EROFS);
    }
    require_parent_directories(old)?;
    require_parent_directories(new)?;
    let is_directory = path_is_directory(old)?;
    let destination = path_is_directory(new).ok();
    if no_replace && destination.is_some() {
        return Err(Errno::EEXIST);
    }
    let (old_mount, old_rel) = resolve_mount(old).ok_or(Errno::EXDEV)?;
    let (new_mount, new_rel) = resolve_mount(new).ok_or(Errno::EXDEV)?;
    if old_mount.id != new_mount.id {
        return Err(Errno::EXDEV); // EXDEV across mounts
    }
    if old == new {
        return Ok(());
    }
    if is_directory {
        if new
            .strip_prefix(old)
            .map_or(false, |suffix| suffix.starts_with('/'))
        {
            return Err(Errno::EINVAL);
        }
        if destination == Some(false) {
            return Err(Errno::ENOTDIR);
        }
        if destination == Some(true)
            && list_dir_path(new)
                .iter()
                .any(|(child, _, _)| child != "." && child != "..")
        {
            return Err(Errno::ENOTEMPTY);
        }
    } else if destination == Some(true) {
        return Err(Errno::EISDIR);
    }

    old_mount
        .fs
        .rename(old, old_rel, new, new_rel, is_directory, no_replace)
}

pub(crate) fn sync_mounts() -> SysResult<()> {
    sync_all_mounts()?;
    persistent::PersistentFs::sync_active()
}

pub(crate) fn space_usage(path: &str) -> Option<(easy_fs::SpaceUsage, bool)> {
    resolve_mount(path)?.0.fs.space_usage()
}

pub fn statfs_magic(path: &str) -> u64 {
    resolve_mount(path).map_or(EXT4_MAGIC, |(mount, _)| mount.magic())
}

pub fn statfs_magic_for_dev(dev: u64) -> u64 {
    if dev == OVERLAY_DEVICE {
        EXT4_MAGIC
    } else if dev == DEV_DEVICE {
        mount::TMPFS_MAGIC
    } else {
        magic_for_dev(dev).unwrap_or(EXT4_MAGIC)
    }
}

pub(super) fn virtual_file_for_proc_path(proc_path: &str) -> Option<Vec<u8>> {
    if proc_path == PAGE_CACHE_PATH {
        let stats = page_cache::statistics();
        return Some(
            alloc::format!(
                concat!(
                    "policy={}\ncapacity={}\nhits={}\nmisses={}\nevictions={}\n",
                    "bypasses={}\nrefaults={}\nresident_pages={}\npinned_pages={}\n",
                    "history_entries={}\next4_sectors_read={}\n"
                ),
                page_cache::policy_name(),
                page_cache::CAPACITY,
                stats.hits,
                stats.misses,
                stats.evictions,
                stats.bypasses,
                stats.refaults,
                stats.resident_pages,
                stats.pinned_pages,
                stats.history_entries,
                ext4::sectors_read(),
            )
            .into_bytes(),
        );
    }
    let text: &str = match proc_path {
        "proc/meminfo" => return Some(procfs::memory_info()),
        "proc/loadavg" => "0.00 0.00 0.00 1/1 1\n",
        "proc/uptime" => {
            let ms = crate::timer::get_time_ms();
            return Some(
                alloc::format!("{}.{:02} 0.00\n", ms / 1000, (ms % 1000) / 10).into_bytes(),
            );
        }
        "proc/version" => "Linux version 6.0.0-rcore (rcore@local) #1\n",
        "proc/cmdline" => "console=ttyS0\n",
        "proc/stat" => "cpu  0 0 0 0 0 0 0 0 0 0\n",
        "proc/cpuinfo" => return Some(procfs::cpu_info()),
        "proc/filesystems" => return Some(filesystems_snapshot()),
        "proc/mounts" => return Some(mounts_snapshot()),
        _ => return procfs::snapshot(proc_path),
    };
    Some(Vec::from(text.as_bytes()))
}

/// 最小 /proc 虚拟文件（供 busybox 的 df/free/uptime 等使用）
pub fn virtual_file(name: &str) -> Option<Vec<u8>> {
    let n = name.trim_start_matches("./").trim_start_matches('/');
    if let Some((mount, rel)) = resolve_mount(n) {
        if let Some(bytes) = mount.fs.virtual_file_bytes(rel) {
            return Some(bytes);
        }
    }
    if n == "proc" || n.starts_with("proc/") {
        return virtual_file_for_proc_path(n);
    }
    None
}

/// /proc 下有哪些文件
pub const PROC_FILES: &[&str] = &[
    "meminfo",
    "loadavg",
    "uptime",
    "version",
    "cmdline",
    "stat",
    "cpuinfo",
    "filesystems",
    "mounts",
    "page_cache",
];

fn merge_child_mounts(dir: &str, entries: &mut Vec<(String, u32, u8)>) {
    for (child, ino) in child_mounts(dir) {
        if let Some(entry) = entries.iter_mut().find(|entry| entry.0 == child) {
            *entry = (child, ino, 2);
        } else {
            entries.push((child, ino, 2));
        }
    }
}

/// 列出某个目录下的条目（名字, inode, 类型）
pub fn list_dir_path(name: &str) -> Vec<(String, u32, u8)> {
    let name = name.trim_start_matches("./").trim_start_matches('/');
    if let Some((mount, rel)) = resolve_mount(name) {
        let mut entries = mount.fs.list_dir(name, rel);
        let dir_key = if is_root_path(name) { "" } else { name };
        merge_child_mounts(dir_key, &mut entries);
        return entries;
    }
    // easy-fs：只有扁平根目录
    let mut entries: Vec<_> = root_names()
        .into_iter()
        .enumerate()
        .map(|(i, n)| (n, (i + 1) as u32, 1u8))
        .collect();
    if is_root_path(name) {
        merge_child_mounts("", &mut entries);
    }
    entries
}

pub fn path_mode_owner(name: &str) -> SysResult<(u16, u32, u32)> {
    if is_root_path(name) {
        return Ok((0o40755, 0, 0));
    }
    if let Some((mount, rel)) = resolve_mount(name) {
        return mount.fs.path_mode_owner(rel);
    }
    open_file(name, OpenFlags::RDONLY)
        .map(|_| (0o100755, 0, 0))
        .ok_or(Errno::ENOENT)
}

pub fn mutate_path_meta(
    name: &str,
    update: impl FnOnce(u16, u32, u32) -> SysResult<(Option<u16>, Option<u32>, Option<u32>)>,
) -> SysResult<()> {
    if is_root_path(name) {
        let _ = update(0o40755, 0, 0)?;
        return Ok(());
    }
    require_parent_directories(name)?;
    let mut once = Some(update);
    let mut adapter = |mode, uid, gid| once.take().unwrap()(mode, uid, gid);
    if let Some((mount, rel)) = resolve_mount(name) {
        return mount.fs.mutate_path_meta(name, rel, &mut adapter);
    }
    let _ = open_file(name, OpenFlags::RDONLY).ok_or(Errno::ENOENT)?;
    let _ = adapter(0o100755, 0, 0)?;
    Ok(())
}
