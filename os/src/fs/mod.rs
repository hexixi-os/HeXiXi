//! VFS namespace operations shared by system calls and boot.

use crate::task::current_credentials;
mod devfs;
mod executable;
pub mod ext4;
mod inode;
pub(crate) mod latency;
pub mod mount;
mod opened;
pub(crate) mod overlay;
pub(crate) mod page_cache;
mod persistent;
mod pipe;
mod procfs;
pub(crate) mod qos;
pub mod random;
mod stdio;
mod symlink;

pub(crate) use devfs::{is_zero_device, DEV_DEVICE};
pub(crate) use opened::DirectoryOpenFile;
pub(crate) use procfs::{is_pagemap, pagemap_read_len};
pub(crate) use stdio::is_terminal;

/// Start the kernel writeback worker once the init process exists. The worker
/// uses init as its owning process but is not a member of its thread list and
/// never activates a user address space.
pub(crate) fn start_background_worker() {
    crate::task::spawn_kernel_worker(
        crate::task::INITPROC.clone(),
        page_cache::background_worker_entry as *const () as usize,
    );
    crate::task::spawn_kernel_worker(
        crate::task::INITPROC.clone(),
        ext4::txn::ext4_txn_worker_entry as *const () as usize,
    );
}
pub use executable::{open_executable, open_dentry_executable, Executable};
pub(crate) use executable::open_inode_executable;
pub use inode::list_apps;
pub use hx_abi::OpenFlags;
pub use hx_vfs_core::OpenFile;
pub(crate) use opened::PathOpenFile;
use opened::open_directory_dentry;
use opened::open_regular;
pub use pipe::{as_pipe, make_pipe_with_flags};
pub use stdio::{Stdin, Stdout};

use alloc::{string::String, sync::Arc, vec::Vec};
use hx_abi::{Errno, StatFs, SysResult};
use hx_vfs_core::{CreateSpec, Dentry, DirEntry, FileSystem, FileType, Inode, InodeMeta, PathLookup};
use lazy_static::lazy_static;
use mount::{filesystems_snapshot, mounts_snapshot};

const PAGE_CACHE_PATH: &str = "proc/page_cache";

lazy_static! {
    pub static ref EXT4: Option<Arc<ext4::Ext4Fs>> = ext4::Ext4Fs::new();
}

pub fn has_ext4() -> bool {
    EXT4.is_some()
}

pub(crate) fn root_dentry() -> Arc<Dentry> {
    mount::root_dentry().effective_dentry()
}

pub(crate) fn process_directory() -> (Arc<Dentry>, Arc<Dentry>) {
    match crate::task::current_task().and_then(|task| task.fs_context()) {
        Some(fs) => fs.directories(),
        None => {
            let root = root_dentry();
            (root.clone(), root)
        }
    }
}

pub(crate) fn resolve_path(path: &str) -> SysResult<Arc<Dentry>> {
    let (cwd, root) = process_directory();
    if !path.starts_with('/') && !directory_is_live(&cwd) {
        return Err(Errno::ENOENT);
    }
    hx_vfs_core::resolve_path(&root, &cwd, path, true)
}

fn lookup_global(path: &str, follow_final: bool) -> SysResult<PathLookup> {
    let root = root_dentry();
    hx_vfs_core::resolve_lookup(&root, &root, if path.is_empty() { "/" } else { path }, follow_final)
}

pub fn exists(name: &str) -> bool {
    matches!(lookup_global(name, false), Ok(PathLookup::Existing(_)))
}

/// UNIX socket addresses use a global name, including a prospective basename for bind.
pub(crate) fn resolve_path_with(path: &str, follow_final: bool) -> SysResult<String> {
    let (cwd, root) = process_directory();
    if !path.starts_with('/') && !directory_is_live(&cwd) {
        return Err(Errno::ENOENT);
    }
    let name = match hx_vfs_core::resolve_lookup(&root, &cwd, path, follow_final)? {
        PathLookup::Existing(dentry) => dentry.full_path(),
        PathLookup::Missing { parent, name } => {
            let parent_path = parent.full_path();
            alloc::format!("{}/{}", parent_path.trim_end_matches('/'), name)
        }
    };
    Ok(String::from(name.trim_start_matches('/')))
}

pub(crate) fn inode_at(dentry: &Dentry) -> SysResult<Arc<dyn Inode>> {
    dentry.inode().filter(|inode| inode.is_live()).ok_or(Errno::ENOENT)
}

pub(crate) fn metadata(dentry: &Dentry) -> SysResult<InodeMeta> {
    inode_at(dentry)?.metadata()
}

pub(crate) fn require_directory(dentry: &Dentry) -> SysResult<()> {
    if metadata(dentry)?.kind == FileType::Directory {
        Ok(())
    } else {
        Err(Errno::ENOTDIR)
    }
}

pub(crate) fn directory_is_live(dentry: &Arc<Dentry>) -> bool {
    dentry.is_connected() && dentry.inode().map_or(false, |inode| inode.is_live())
}

pub(crate) fn working_directory(name: &str) -> SysResult<Arc<Dentry>> {
    let root = root_dentry();
    let dentry = hx_vfs_core::resolve_path(&root, &root, name, true)?;
    require_directory(&dentry)?;
    Ok(dentry)
}

pub(crate) fn create_spec(parent: &Dentry, kind: FileType, mut mode: u16, rdev: (u32, u32)) -> SysResult<CreateSpec> {
    let meta = metadata(parent)?;
    let (uid, gid, keep_setgid) = crate::task::current_task()
        .and_then(|task| task.process.upgrade())
        .map_or((0, 0, true), |_| {
            let credentials = current_credentials();
            (
                credentials.fsuid,
                credentials.fsgid,
                credentials.euid == 0
                    || credentials.egid == meta.gid
                    || credentials.groups.contains(&meta.gid),
            )
        });
    let gid = if meta.mode & 0o2000 != 0 {
        if kind == FileType::Directory {
            mode |= 0o2000;
        } else if !keep_setgid {
            mode &= !0o2000;
        }
        meta.gid
    } else {
        gid
    };
    Ok(CreateSpec { kind, mode, uid, gid, rdev })
}

pub(crate) fn open_dentry(mut dentry: Arc<Dentry>, flags: OpenFlags, mode: u16) -> SysResult<Arc<dyn OpenFile>> {
    if flags.contains(OpenFlags::DIRECTORY) && !flags.contains(OpenFlags::TMPFILE)
        && metadata(&dentry)?.kind == FileType::Regular && mount::is_legacy_mount(&dentry)
    {
        dentry = dentry.logical_parent().ok_or(Errno::ENOTDIR)?;
    }
    let inode = inode_at(&dentry)?;
    let filesystem = dentry.fs();
    let kind = inode.metadata()?.kind;
    let opened = if flags.contains(OpenFlags::TMPFILE) {
        if !flags.intersects(OpenFlags::WRONLY | OpenFlags::RDWR) || flags.contains(OpenFlags::CREAT) {
            return Err(Errno::EINVAL);
        }
        require_directory(&dentry)?;
        let spec = create_spec(&dentry, FileType::Regular, mode, (0, 0))?;
        inode.create_tmpfile(spec)?.open(None, flags)?
    } else {
        if flags.contains(OpenFlags::DIRECTORY) && kind != FileType::Directory {
            return Err(Errno::ENOTDIR);
        }
        if flags.contains(OpenFlags::PATH) {
            Arc::new(PathOpenFile { dentry, flags, filesystem })
        } else {
            if kind == FileType::Symlink {
                return Err(Errno::ELOOP);
            }
            inode.open(Some(dentry), flags)?
        }
    };
    Ok(opened)
}

pub fn open_dyn_with_mode(name: &str, flags: OpenFlags, mode: u16) -> SysResult<Arc<dyn OpenFile>> {
    let dentry = match lookup_global(name, !flags.contains(OpenFlags::NOFOLLOW))? {
        PathLookup::Existing(_) if flags.contains(OpenFlags::CREAT | OpenFlags::EXCL) => return Err(Errno::EEXIST),
        PathLookup::Existing(dentry) => dentry,
        PathLookup::Missing { parent, name } if flags.contains(OpenFlags::CREAT) && !flags.contains(OpenFlags::DIRECTORY) => {
            let spec = create_spec(&parent, FileType::Regular, mode, (0, 0))?;
            parent.create_child(&name, spec)?
        }
        _ => return Err(Errno::ENOENT),
    };
    open_dentry(dentry, flags, mode)
}

pub(crate) fn readdir(dentry: &Arc<Dentry>) -> SysResult<Vec<DirEntry>> {
    let inode = inode_at(dentry)?;
    let parent_ino = dentry.logical_parent().and_then(|parent| parent.inode())
        .map_or(inode.ino(), |parent| parent.ino());
    let mut entries = alloc::vec![
        DirEntry { name: String::from("."), ino: inode.ino(), kind: FileType::Directory },
        DirEntry { name: String::from(".."), ino: parent_ino, kind: FileType::Directory },
    ];
    entries.extend(inode.readdir(0)?.into_iter().filter(|entry| entry.name != "." && entry.name != ".."));
    let cached: Vec<_> = dentry.children.read().values().cloned().collect();
    for child in cached {
        if !child.is_mountpoint() {
            continue;
        }
        let Some(inode) = child.effective_dentry().inode() else { continue };
        let name = child.name();
        let mounted = DirEntry { name, ino: inode.ino(), kind: inode.metadata()?.kind };
        if let Some(entry) = entries.iter_mut().find(|entry| entry.name == mounted.name) {
            *entry = mounted;
        } else {
            entries.push(mounted);
        }
    }
    Ok(entries)
}

pub fn init_runtime_dirs() {
    if !has_ext4() {
        return;
    }
    if let Ok(directory) = working_directory("dev/shm") {
        let _ = mount::mount_tmpfs_at_boot(directory);
    }
    for (path, mode) in [("tmp", 0o1777), ("var", 0o755), ("var/tmp", 0o1777)] {
        if let Ok(PathLookup::Missing { parent, name }) = lookup_global(path, true) {
            let _ = parent.create_child(&name, CreateSpec::new(FileType::Directory, mode));
        }
    }
    for path in ["tmp", "var/tmp"] {
        if let Ok(directory) = working_directory(path) {
            if readdir(&directory).map_or(false, |entries| entries.len() == 2) {
                let _ = mount::mount_tmpfs_at_boot(directory);
            }
        }
    }
    let root = root_dentry();
    if exists("lib") && !exists("lib64") {
        let _ = root.symlink_child("lib64", "/lib");
    } else if exists("lib64") && !exists("lib") {
        let _ = root.symlink_child("lib", "/lib64");
    }
}

pub(crate) fn sync_mounts() -> SysResult<()> {
    mount::sync_all_mounts()?;
    persistent::PersistentFs::sync_active()
}

pub(crate) fn filesystem_stats(fs: &dyn FileSystem) -> SysResult<StatFs> {
    mount::statfs(fs)
}

pub(crate) fn statfs_by_dev(dev: u64) -> SysResult<StatFs> {
    mount::filesystem_for_dev(dev).map_or_else(
        || Ok(default_statfs(mount::EXT4_MAGIC)),
        |fs| filesystem_stats(fs.as_ref()),
    )
}

pub(crate) fn file_identity(file: &dyn OpenFile) -> Option<(u64, u64)> {
    let meta = file.metadata().ok()?;
    (meta.ino != 0).then_some((meta.dev, meta.ino))
}

pub(crate) fn mapping_size(file: &dyn OpenFile) -> Option<usize> {
    let inode = file.inode()?;
    let meta = inode.metadata().ok()?;
    (meta.kind == FileType::Regular
        && (inode.page_cache().is_some() || inode.as_any().is::<overlay::OverlayInode>()))
        .then_some(meta.size as usize)
}

pub(crate) fn supports_mapped_writes(file: &dyn OpenFile) -> bool {
    file.inode().map_or(false, |inode| {
        overlay::supports_mapped_writes(inode.as_ref())
            || persistent::supports_mapped_writes(inode.as_ref())
            || ext4::supports_mapped_writes(inode.as_ref())
    })
}

pub(crate) fn mapping_page(file: &dyn OpenFile, offset: usize, shared: bool) -> SysResult<Arc<crate::mm::FrameTracker>> {
    let inode = file.inode().ok_or(Errno::EFAULT)?;
    if let Some(result) = overlay::mapping_page(inode.as_ref(), offset, shared) {
        return result;
    }
    let index = (offset / crate::config::PAGE_SIZE) as u64;
    let access = if shared && file.writable() {
        hx_vfs_core::CacheAccess::Write
    } else {
        hx_vfs_core::CacheAccess::Fault
    };
    let cache = inode.page_cache().ok_or(Errno::EFAULT)?;
    let page = cache.get_or_load_page(index, access)?.ok_or(Errno::EFAULT)?;
    let frame = page.backing().as_any().downcast_ref::<page_cache::FramePageBacking>().ok_or(Errno::EFAULT)?;
    Ok(frame.frame().clone())
}

fn default_statfs(magic: u64) -> StatFs {
    StatFs {
        f_type: magic as i64,
        f_bsize: 4096,
        f_blocks: 16384,
        f_bfree: 12000,
        f_bavail: 12000,
        f_files: 4096,
        f_ffree: 3000,
        f_namelen: 255,
        f_frsize: 4096,
        ..StatFs::default()
    }
}

pub(super) fn virtual_file_for_proc_path(proc_path: &str) -> Option<Vec<u8>> {
    if proc_path == PAGE_CACHE_PATH {
        let ext = page_cache::extended_statistics();
        let stats = ext.base;
        let wmark = crate::mm::watermarks();
        return Some(
            alloc::format!(
                concat!(
                    "policy={}\ncapacity={}\nhits={}\nmisses={}\nevictions={}\n",
                    "bypasses={}\nrefaults={}\nresident_pages={}\npinned_pages={}\n",
                    "history_entries={}\next4_sectors_read={}\n",
                    "shards={}\nactive_pages={}\ninactive_pages={}\n",
                    "direct_reclaims={}\ndirty_writebacks={}\n",
                    "dirty_foreground={}\ndirty_background={}\n",
                    "dirty_budget={}\ndirty_background_limit={}\n",
                    "dirty_critical={}\ndirty_critical_reserve={}\n",
                    "free_frames={}\nwmark_min={}\nwmark_low={}\nwmark_high={}\n"
                ),
                page_cache::policy_name(),
                page_cache::dynamic_capacity(),
                stats.hits,
                stats.misses,
                stats.evictions,
                stats.bypasses,
                stats.refaults,
                stats.resident_pages,
                stats.pinned_pages,
                stats.history_entries,
                ext4::sectors_read(),
                page_cache::NUM_SHARDS,
                ext.active_pages,
                ext.inactive_pages,
                ext.direct_reclaims,
                ext.dirty_writebacks,
                page_cache::dirty_foreground_pages(),
                page_cache::dirty_background_pages(),
                page_cache::dirty_budget(),
                page_cache::background_dirty_limit(),
                page_cache::dirty_critical_pages(),
                page_cache::critical_dirty_reserve(),
                crate::mm::free_frame_count(),
                wmark.min,
                wmark.low,
                wmark.high,
            )
            .into_bytes(),
        );
    }
    let text: &str = match proc_path {
        "proc/io_qos" => return Some(qos::snapshot()),
        "proc/schedstat" => return Some(crate::task::schedstat()),
        "proc/sched_latency" => return Some(crate::task::sched_latency_snapshot()),
        "proc/fs_latency" => return Some(latency::snapshot()),
        "proc/sched_groups" => return Some(crate::task::sched_groups_snapshot()),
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
    "schedstat",
    "sched_latency",
    "fs_latency",
    "sched_groups",
    "io_qos",
];
