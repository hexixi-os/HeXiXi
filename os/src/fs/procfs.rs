use super::mount::PROC_MAGIC;
use super::{default_statfs, open_directory_dentry, open_regular, page_cache};
use crate::config::PAGE_SIZE;
use crate::task::current_credentials;
use crate::mm::{VirtPageNum, USER_END};
use crate::task::files::Files;
use crate::task::{pid2process, ProcessControlBlock, TaskControlBlock, TaskStatus};
use alloc::{
    format,
    string::String,
    sync::{Arc, Weak},
    vec::Vec,
};
use core::any::Any;
use hx_abi::{Errno, OpenFlags, StatFs, SysResult};
use hx_driver_core::BlockDevice;
use hx_vfs_core::{
    Dentry, DirEntry, FileSystem, FileSystemType, FileType, Inode, InodeMeta, MountFlags, OpenFile,
};

const PROCESS_FILES: &[&str] = &["stat", "status", "cmdline", "mounts", "maps", "cwd", "exe", "pagemap", "sched"];
const PROCESS_DIRS: &[&str] = &["fd", "task"];

pub(super) struct ProcFs {
    fs_id: usize,
    root: Arc<Dentry>,
}

impl ProcFs {
    pub(super) fn new() -> Arc<Self> {
        let fs_id = page_cache::new_fs_id();
        Arc::new_cyclic(|weak: &Weak<Self>| {
            let fs: Weak<dyn FileSystem> = weak.clone();
            let inode = ProcInode {
                path: String::from("proc"),
                ino: 99,
                dev: fs_id as u64,
                kind: FileType::Directory,
                scope: None,
                snapshot: None,
            };
            Self {
                fs_id,
                root: Dentry::new_root(fs, Arc::new(inode)),
            }
        })
    }
}

impl FileSystem for ProcFs {
    fn fs_id(&self) -> usize {
        self.fs_id
    }

    fn fs_type(&self) -> &'static str {
        "proc"
    }

    fn magic(&self) -> u64 {
        PROC_MAGIC
    }

    fn root_dentry(&self) -> Arc<Dentry> {
        self.root.clone()
    }

    fn statfs(&self) -> SysResult<StatFs> {
        Ok(default_statfs(self.magic()))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub(super) struct ProcFsType;

impl FileSystemType for ProcFsType {
    fn name(&self) -> &'static str {
        "proc"
    }

    fn mount(
        &self,
        _source: &str,
        _dev: Option<Arc<dyn BlockDevice>>,
        _flags: MountFlags,
    ) -> SysResult<Arc<dyn FileSystem>> {
        Ok(ProcFs::new())
    }
}

#[derive(Clone)]
struct ProcScope {
    pid: usize,
    process: Weak<ProcessControlBlock>,
    thread: Option<(usize, Weak<TaskControlBlock>)>,
}

impl ProcScope {
    fn files(&self, process: &ProcessControlBlock) -> Option<Arc<Files>> {
        if let Some((_, thread)) = &self.thread {
            thread.upgrade()?.files()
        } else {
            // /proc/<tgid>/fd is the leader view, not an arbitrary survivor.
            process.inner_exclusive_access().tasks.first()?.as_ref()?.files()
        }
    }

    fn live_process(&self) -> Option<Arc<ProcessControlBlock>> {
        let process = self.process.upgrade()?;
        pid2process(self.pid).filter(|current| Arc::ptr_eq(current, &process))?;
        if let Some((_, thread)) = &self.thread {
            if thread
                .upgrade()?
                .inner_exclusive_access()
                .exit_code
                .is_some()
            {
                return None;
            }
        }
        Some(process)
    }
}

struct ProcInode {
    path: String,
    ino: u64,
    dev: u64,
    kind: FileType,
    scope: Option<ProcScope>,
    snapshot: Option<Vec<u8>>,
}

/// Use per-PID and per-TID inode ranges, with space for all fd numbers in each range.
fn scoped_ino(id: usize, thread: bool, local: u32) -> u64 {
    const LOCAL_BITS: u32 = 21;
    (((id as u64 + 1) * 2 + u64::from(thread)) << LOCAL_BITS) | u64::from(local)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tunable {
    RtRuntimeUs,
    RtPeriodUs,
    LatencyStats,
    QosAblation,
}

fn tunable(path: &str) -> Option<Tunable> {
    match path {
        "proc/sys/kernel/sched_rt_runtime_us" => Some(Tunable::RtRuntimeUs),
        "proc/sys/kernel/sched_rt_period_us" => Some(Tunable::RtPeriodUs),
        "proc/sys/kernel/sched_latency_stats" => Some(Tunable::LatencyStats),
        "proc/sys/kernel/qos_ablation" => Some(Tunable::QosAblation),
        _ => None,
    }
}

fn tunable_read(kind: Tunable) -> Vec<u8> {
    let text = match kind {
        Tunable::RtRuntimeUs => alloc::format!("{}\n", crate::task::rt_runtime_us()),
        Tunable::RtPeriodUs => alloc::format!("{}\n", crate::task::rt_period_us()),
        Tunable::LatencyStats => alloc::format!(
            "{}\n",
            usize::from(crate::task::sched_latency_enabled())
        ),
        Tunable::QosAblation => alloc::format!("{}\n", crate::fs::qos::ablation_mask()),
    };
    text.into_bytes()
}

fn current_privileged() -> bool {
    let process = crate::task::current_process();
    let inner = process.inner_exclusive_access();
    current_credentials().euid == 0 || current_credentials().caps[0][0] & (1 << 23) != 0
}

fn tunable_write(kind: Tunable, buf: &[u8]) -> SysResult<usize> {
    if !current_privileged() {
        return Err(Errno::EPERM);
    }
    let text = core::str::from_utf8(buf).map_err(|_| Errno::EINVAL)?;
    let value: i64 = text.trim().parse().map_err(|_| Errno::EINVAL)?;
    match kind {
        Tunable::RtRuntimeUs => crate::task::set_rt_runtime_us(value)?,
        Tunable::RtPeriodUs => {
            if value < 0 {
                return Err(Errno::EINVAL);
            }
            crate::task::set_rt_period_us(value as u64)?;
        }
        Tunable::LatencyStats => {
            if value != 0 && value != 1 {
                return Err(Errno::EINVAL);
            }
            crate::task::set_sched_latency_enabled(value == 1);
        }
        Tunable::QosAblation => {
            if value < 0 || !crate::fs::qos::set_ablation_mask(value as usize) {
                return Err(Errno::EINVAL);
            }
        }
    }
    Ok(buf.len())
}

impl ProcInode {
    fn child_ino(&self, name: &str, local: u32) -> u64 {
        if self.path == "proc" {
            return parse_decimal(name).map_or(u64::from(local), |pid| scoped_ino(pid, false, 0));
        }
        let Some(scope) = &self.scope else {
            return u64::from(local);
        };
        if let Some((tid, _)) = &scope.thread {
            return scoped_ino(*tid, true, local);
        }
        if self.path.ends_with("/task") {
            if let Some(tid) = parse_decimal(name) {
                return scoped_ino(tid, true, 0);
            }
        }
        scoped_ino(scope.pid, false, local)
    }

    fn child(&self, name: &str, local: u32, kind: FileType, scope: Option<ProcScope>) -> Self {
        Self {
            path: format!("{}/{}", self.path, name),
            ino: self.child_ino(name, local),
            dev: self.dev,
            kind,
            scope,
            snapshot: None,
        }
    }

    fn list(&self) -> SysResult<Vec<(String, u32, u8)>> {
        if self.kind != FileType::Directory {
            return Err(Errno::ENOTDIR);
        }
        let process = self.live_process()?;
        if let (Some(scope), Some(process)) = (&self.scope, process) {
            if self.path.ends_with("/fd") {
                let files = scope.files(&process).ok_or(Errno::ENOENT)?;
                return Ok(fd_entries(scope.pid, &files));
            }
        }
        entries(&self.path).ok_or(Errno::ENOENT)
    }

    fn live_process(&self) -> SysResult<Option<Arc<ProcessControlBlock>>> {
        self.scope
            .as_ref()
            .map(|scope| scope.live_process().ok_or(Errno::ENOENT))
            .transpose()
    }

    fn is_pagemap(&self) -> bool {
        self.path.ends_with("/pagemap")
    }

    fn read_pagemap(&self, offset: usize, buf: &mut [u8]) -> SysResult<usize> {
        let count = pagemap_read_len(offset, buf.len())?;
        if count == 0 {
            return Ok(0);
        }
        let first = offset / 8;
        let end = first.checked_add(count / 8).ok_or(Errno::EOVERFLOW)?;
        // A sequential read holds the cursor lock. Avoid the lower-level PID
        // table lock and never follow a recycled PID.
        let Some(process) = self.scope.as_ref().and_then(|scope| scope.process.upgrade()) else {
            return Ok(0);
        };
        let inner = process.inner_exclusive_access();
        if inner.is_zombie {
            return Ok(0);
        }
        let memory = process.memory_exclusive_access();
        drop(inner);
        for (vpn, entry) in (first..end).zip(buf[..count].chunks_exact_mut(8)) {
            let present = memory.space.is_user_page_resident(VirtPageNum(vpn));
            entry.copy_from_slice(&(u64::from(present) << 63).to_ne_bytes());
        }
        Ok(count)
    }

    fn snapshot_bytes(&self) -> SysResult<Vec<u8>> {
        let _process = self.live_process()?;
        super::virtual_file_for_proc_path(&self.path).ok_or(Errno::ENOENT)
    }
}

pub(crate) fn is_pagemap(file: &dyn OpenFile) -> bool {
    file.inode().map_or(false, |inode| {
        inode.as_any().downcast_ref::<ProcInode>().map_or(false, ProcInode::is_pagemap)
    })
}

pub(crate) fn pagemap_read_len(offset: usize, len: usize) -> SysResult<usize> {
    if offset % 8 != 0 || len % 8 != 0 {
        return Err(Errno::EINVAL);
    }
    // Clip before adding the entry index, including seeks near off_t::MAX.
    let remaining = (USER_END / PAGE_SIZE * 8).saturating_sub(offset);
    Ok(len.min(remaining))
}

fn proc_entry_kind(kind: u8) -> FileType {
    match kind {
        2 => FileType::Directory,
        7 => FileType::Symlink,
        _ => FileType::Regular,
    }
}

impl Inode for ProcInode {
    fn ino(&self) -> u64 {
        self.ino
    }

    fn metadata(&self) -> SysResult<InodeMeta> {
        let perm = match self.kind {
            FileType::Directory => 0o555,
            FileType::Symlink => 0o777,
            _ if tunable(&self.path).is_some() => 0o644,
            _ => 0o444,
        };
        let mut meta = InodeMeta::new(self.ino, self.dev, self.kind, perm);
        if let Some(bytes) = &self.snapshot {
            meta.size = bytes.len() as u64;
        } else if self.kind == FileType::Symlink {
            meta.size = self.readlink_bytes()?.len() as u64;
        } else if self.kind == FileType::Directory && !self.is_live() {
            meta.nlink = 0;
        }
        Ok(meta)
    }

    fn is_volatile(&self) -> bool {
        self.path == "proc" || self.scope.is_some()
    }

    fn is_live(&self) -> bool {
        self.live_process().is_ok()
    }

    fn lookup(&self, name: &str) -> SysResult<Arc<dyn Inode>> {
        if self.kind != FileType::Directory {
            return Err(Errno::ENOTDIR);
        }
        if matches!(name, "." | "..") {
            return Err(Errno::ENOENT);
        }
        if self.path == "proc" {
            if let Some(pid) = parse_decimal(name) {
                let process = pid2process(pid).ok_or(Errno::ENOENT)?;
                let scope = ProcScope {
                    pid,
                    process: Arc::downgrade(&process),
                    thread: None,
                };
                return Ok(Arc::new(self.child(
                    name,
                    0,
                    FileType::Directory,
                    Some(scope),
                )));
            }
            let (_, local, kind) = root_entries()
                .find(|(child, _, _)| *child == name)
                .ok_or(Errno::ENOENT)?;
            return Ok(Arc::new(self.child(
                name,
                local,
                proc_entry_kind(kind),
                None,
            )));
        }
        if let (Some(scope), Some(process)) = (&self.scope, self.live_process()?) {
            if self.path.ends_with("/task") {
                let tid = parse_decimal(name).ok_or(Errno::ENOENT)?;
                let inner = process.inner_exclusive_access();
                let thread = inner
                    .tasks
                    .iter()
                    .flatten()
                    .find(|thread| {
                        thread.linux_tid() == tid
                            && thread.inner_exclusive_access().exit_code.is_none()
                    })
                    .map(Arc::downgrade)
                    .ok_or(Errno::ENOENT)?;
                drop(inner);
                let scope = ProcScope {
                    thread: Some((tid, thread)),
                    ..scope.clone()
                };
                return Ok(Arc::new(self.child(
                    name,
                    0,
                    FileType::Directory,
                    Some(scope),
                )));
            }
            if self.path.ends_with("/fd") {
                let fd = parse_decimal(name).ok_or(Errno::ENOENT)?;
                if !scope.files(&process).map_or(false, |files| files.contains(fd)) {
                    return Err(Errno::ENOENT);
                }
                return Ok(Arc::new(self.child(
                    name,
                    2000 + fd as u32,
                    FileType::Symlink,
                    Some(scope.clone()),
                )));
            }
        }
        let (_, local, kind) = self
            .list()?
            .into_iter()
            .find(|(child, _, _)| child == name)
            .ok_or(Errno::ENOENT)?;
        Ok(Arc::new(self.child(
            name,
            local,
            proc_entry_kind(kind),
            self.scope.clone(),
        )))
    }

    fn readdir(&self, offset: usize) -> SysResult<Vec<DirEntry>> {
        Ok(self
            .list()?
            .into_iter()
            .filter(|(name, _, _)| name != "." && name != "..")
            .skip(offset)
            .map(|(name, local, kind)| DirEntry {
                ino: self.child_ino(&name, local),
                kind: proc_entry_kind(kind),
                name,
            })
            .collect())
    }

    fn readlink(&self) -> SysResult<String> {
        String::from_utf8(self.readlink_bytes()?).map_err(|_| Errno::EINVAL)
    }

    fn readlink_bytes(&self) -> SysResult<Vec<u8>> {
        if self.kind != FileType::Symlink {
            return Err(Errno::EINVAL);
        }
        let process = self.live_process()?;
        if let (Some(scope), Some(process), Some((parent, name))) =
            (&self.scope, process, self.path.rsplit_once('/'))
        {
            if parent.ends_with("/fd") {
                let files = scope.files(&process).ok_or(Errno::ENOENT)?;
                let fd = parse_decimal(name).ok_or(Errno::ENOENT)?;
                return fd_target(&files, fd).ok_or(Errno::ENOENT);
            }
        }
        symlink_target(&self.path).ok_or(Errno::ENOENT)
    }

    fn read_at(&self, offset: usize, buf: &mut [u8]) -> SysResult<usize> {
        if self.kind != FileType::Regular {
            return Err(Errno::EINVAL);
        }
        if self.is_pagemap() {
            return self.read_pagemap(offset, buf);
        }
        let contents;
        let bytes = match &self.snapshot {
            Some(bytes) => bytes,
            None => {
                contents = self.snapshot_bytes()?;
                &contents
            }
        };
        let remaining = bytes.get(offset..).unwrap_or_default();
        let count = remaining.len().min(buf.len());
        buf[..count].copy_from_slice(&remaining[..count]);
        Ok(count)
    }

    fn write_at(&self, offset: usize, buf: &[u8]) -> SysResult<usize> {
        let Some(kind) = tunable(&self.path) else {
            return Err(Errno::EROFS);
        };
        if offset != 0 {
            return Err(Errno::EINVAL);
        }
        tunable_write(kind, buf)
    }

    fn truncate(&self, new_size: usize) -> SysResult<()> {
        if tunable(&self.path).is_some() && new_size == 0 {
            Ok(())
        } else {
            Err(Errno::EROFS)
        }
    }

    fn open(
        self: Arc<Self>,
        dentry: Option<Arc<Dentry>>,
        flags: OpenFlags,
    ) -> SysResult<Arc<dyn OpenFile>> {
        if flags.contains(OpenFlags::CREAT | OpenFlags::EXCL) {
            return Err(Errno::EEXIST);
        }
        if self.kind == FileType::Directory {
            let _process = self.live_process()?;
            return open_directory_dentry(self, dentry, flags);
        }
        if flags.contains(OpenFlags::DIRECTORY) {
            return Err(Errno::ENOTDIR);
        }
        if self.kind == FileType::Symlink {
            return Err(Errno::ELOOP);
        }
        if tunable(&self.path).is_some() {
            // Tunable sysctl files must stay live so writes reach the kernel;
            // they are not snapshot copies like read-only proc files.
            return open_regular(self, dentry, flags);
        }
        if flags.intersects(OpenFlags::WRONLY | OpenFlags::RDWR | OpenFlags::TRUNC) {
            return Err(Errno::EROFS);
        }
        if self.is_pagemap() {
            let process = self.live_process()?.ok_or(Errno::ENOENT)?;
            if !Arc::ptr_eq(&process, &crate::task::current_process()) {
                return Err(Errno::ENOENT);
            }
            return open_regular(self, dentry, flags);
        }
        let bytes = self.snapshot_bytes()?;
        let snapshot = Arc::new(Self {
            path: self.path.clone(),
            ino: self.ino,
            dev: self.dev,
            kind: self.kind,
            scope: None,
            snapshot: Some(bytes),
        });
        open_regular(snapshot, dentry, flags)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub(super) fn memory_info() -> Vec<u8> {
    let kb_per_page = crate::config::PAGE_SIZE / 1024;
    let total = crate::mm::ram_end().saturating_sub(crate::arch::RAM_BASE) / 1024;
    let free = crate::mm::free_frame_count() * kb_per_page;
    let stats = page_cache::statistics();
    let cached = stats.resident_pages * kb_per_page;
    let reclaimable = stats.resident_pages.saturating_sub(stats.pinned_pages) * kb_per_page;
    let available = free.saturating_add(reclaimable).min(total);
    format!(
        "MemTotal:       {:8} kB\nMemFree:        {:8} kB\nMemAvailable:   {:8} kB\nCached:         {:8} kB\n",
        total, free, available, cached
    )
    .into_bytes()
}

pub(super) fn cpu_info() -> Vec<u8> {
    #[cfg(feature = "smp")]
    let mask = crate::arch::online_hart_mask();
    #[cfg(not(feature = "smp"))]
    let mask = 1usize << crate::arch::hart_id();
    let mut info = String::new();
    for hart in (0..usize::BITS).filter(|&hart| mask & (1usize << hart) != 0) {
        use core::fmt::Write;
        let _ = writeln!(
            info,
            "processor\t: {}\nmodel name\t: {}\n",
            hart,
            crate::arch::NAME
        );
    }
    info.into_bytes()
}

fn parse_decimal(s: &str) -> Option<usize> {
    if s.is_empty()
        || !s.bytes().all(|byte| byte.is_ascii_digit())
        || (s.len() > 1 && s.starts_with('0'))
    {
        return None;
    }
    s.parse().ok()
}

fn pid_path(path: &str) -> Option<(usize, &str)> {
    let rest = path.strip_prefix("proc/")?;
    let (pid, entry) = rest.split_once('/').unwrap_or((rest, ""));
    Some((parse_decimal(pid)?, entry))
}

fn resolve_task_entry(pid: usize, entry: &str) -> Option<(usize, &str)> {
    if let Some(rest) = entry.strip_prefix("task/") {
        let (tid_str, sub) = rest.split_once('/').unwrap_or((rest, ""));
        let tid = parse_decimal(tid_str)?;
        let process = crate::task::pid2process(pid)?;
        let inner = process.inner_exclusive_access();
        let has_tid = inner
            .tasks
            .iter()
            .flatten()
            .any(|t| t.linux_tid() == tid && t.inner_exclusive_access().exit_code.is_none());
        has_tid.then_some((tid, sub))
    } else {
        Some((pid, entry))
    }
}

fn sysctl_value(path: &str) -> Option<&'static str> {
    match path {
        "proc/sys/kernel/pid_max" => Some("32768\n"),
        "proc/sys/kernel/threads-max" => Some("4096\n"),
        "proc/sys/kernel/tainted" => Some("0\n"),
        "proc/sys/kernel/osrelease" => Some("6.0.0-rcore\n"),
        "proc/sys/kernel/ostype" => Some("Linux\n"),
        "proc/sys/kernel/ngroups_max" => Some("65536\n"),
        "proc/sys/kernel/overflowuid" => Some("65534\n"),
        "proc/sys/kernel/overflowgid" => Some("65534\n"),
        "proc/sys/fs/file-max" => Some("65536\n"),
        "proc/sys/fs/pipe-max-size" => Some("1048576\n"),
        "proc/sys/vm/overcommit_memory" => Some("0\n"),
        "proc/sys/vm/max_map_count" => Some("65530\n"),
        _ => None,
    }
}

fn fd_target(files: &Files, fd: usize) -> Option<Vec<u8>> {
    let file = files.lookup(fd)?;
    if let Some(dentry) = file.dentry() {
        let mut path = dentry.full_path();
        if !dentry.is_connected() {
            path.push_str(" (deleted)");
        }
        return Some(path.into_bytes());
    }
    if super::is_terminal(file.as_ref()) {
        return Some(Vec::from(&b"/dev/console"[..]));
    }
    if let Some((dev, ino)) = super::file_identity(file.as_ref()) {
        if dev == super::DEV_DEVICE {
            let dev_name = match ino {
                301 => Some("/dev/null"),
                302 => Some("/dev/zero"),
                303 => Some("/dev/tty"),
                304 => Some("/dev/console"),
                306 => Some("/dev/random"),
                307 => Some("/dev/urandom"),
                _ => None,
            };
            if let Some(name) = dev_name {
                return Some(Vec::from(name.as_bytes()));
            }
        }
    }
    if file.metadata().map_or(false, |meta| meta.kind == FileType::Socket) {
        return Some(format!("socket:[{}]", fd).into_bytes());
    }
    return Some(format!("anon_inode:[fd-{}]", fd).into_bytes());
}

pub(super) fn symlink_target(path: &str) -> Option<Vec<u8>> {
    if path == "proc/self" {
        let task = crate::task::current_task()?;
        return Some(format!("{}", task.process.upgrade()?.getpid()).into_bytes());
    }
    if path == "proc/thread-self" {
        let task = crate::task::current_task()?;
        let pid = task.process.upgrade()?.getpid();
        return Some(format!("{}/task/{}", pid, task.linux_tid()).into_bytes());
    }
    let (pid, raw_entry) = pid_path(path)?;
    let (tid, entry) = resolve_task_entry(pid, raw_entry)?;
    let process = crate::task::pid2process(pid)?;
    let inner = process.inner_exclusive_access();
    if let Some(fd_str) = entry.strip_prefix("fd/") {
        let files = inner.tasks.iter().flatten().find(|task| task.linux_tid() == tid)?.files()?;
        drop(inner);
        return fd_target(&files, parse_decimal(fd_str)?);
    }
    match entry {
        "cwd" => {
            let fs = inner.tasks.iter().flatten().find(|task| task.linux_tid() == tid)?.fs_context()?;
            drop(inner);
            let cwd = fs.cwd();
            super::directory_is_live(&cwd).then(|| cwd.full_path().into_bytes())
        }
        "exe" => Some(format!("/{}", inner.executable.as_deref()?.trim_start_matches('/')).into_bytes()),
        _ => None,
    }
}

pub(super) fn snapshot(path: &str) -> Option<Vec<u8>> {
    if let Some(kind) = tunable(path) {
        return Some(tunable_read(kind));
    }
    if let Some(val) = sysctl_value(path) {
        return Some(Vec::from(val.as_bytes()));
    }
    if let Some(ipc_kind) = path.strip_prefix("proc/sysvipc/") {
        return crate::syscall::sysvipc::proc_snapshot(ipc_kind);
    }
    let (pid, raw_entry) = pid_path(path)?;
    let (tid, entry) = resolve_task_entry(pid, raw_entry)?;
    if !matches!(entry, "stat" | "status" | "cmdline" | "mounts" | "maps" | "sched") {
        return None;
    }
    if entry == "mounts" {
        return Some(super::mount::mounts_snapshot());
    }
    let process = crate::task::pid2process(pid)?;
    if entry == "maps" {
        return Some(process.memory_exclusive_access().space.maps_snapshot().into_bytes());
    }
    // Release the target's address-space lock before taking process and task locks.
    let locked_kb = (entry == "status").then(|| {
        process.memory_exclusive_access().space.locked_pages() * (crate::config::PAGE_SIZE / 1024)
    });
    let inner = process.inner_exclusive_access();
    if entry == "sched" {
        let task = inner.tasks.iter().flatten().find(|task| task.linux_tid() == tid)?;
        return Some(crate::task::sched_snapshot(task).into_bytes());
    }
    if entry == "cmdline" {
        return Some(inner.cmdline.as_deref().unwrap_or_default().to_vec());
    }
    let name = inner
        .executable
        .as_deref()
        .and_then(|path| path.rsplit('/').next())
        .unwrap_or("init");
    let parent = inner
        .parent
        .as_ref()
        .and_then(|parent| parent.upgrade())
        .map_or(0, |parent| parent.getpid());
    let threads = inner.thread_count();
    // Both the process entry and task entries report the selected thread's state.
    let state = if inner.is_zombie && tid == pid {
        'Z'
    } else if inner.job_stopped {
        'T'
    } else {
        let task = inner.tasks.iter().flatten().find(|task| task.linux_tid() == tid)?;
        let task = task.inner_exclusive_access();
        match (task.exit_code, task.task_status) {
            (Some(_), _) => 'Z',
            (_, TaskStatus::Running | TaskStatus::Ready) => 'R',
            (_, TaskStatus::Blocking) => 'S',
        }
    };
    // /proc/self selects the group leader's snapshot; /proc/thread-self and
    // explicit /proc/<pid>/task/<tid> select the addressed live task.
    let cred = if tid == pid {
        inner.leader_cred.clone()
    } else {
        inner.tasks.iter().flatten().find(|task| task.linux_tid() == tid)?.credentials()
    };
    let text = if let Some(locked_kb) = locked_kb {
        let groups = cred
            .groups
            .iter()
            .map(|g| format!("{}", g))
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            "Name:\t{}\nState:\t{}\nTgid:\t{}\nPid:\t{}\nPPid:\t{}\nUid:\t{}\t{}\t{}\t{}\nGid:\t{}\t{}\t{}\t{}\nGroups:\t{}\nVmLck:\t{} kB\nThreads:\t{}\n",
            name,
            state,
            pid,
            tid,
            parent,
            cred.uid,
            cred.euid,
            cred.suid,
            cred.fsuid,
            cred.gid,
            cred.egid,
            cred.sgid,
            cred.fsgid,
            groups,
            locked_kb,
            threads
        )
    } else {
        let mut fields = ["0"; 49];
        let parent = format!("{}", parent);
        let pgrp = format!("{}", inner.pgid.0);
        let session = format!("{}", inner.sid.0);
        let threads = format!("{}", threads);
        fields[0] = &parent;
        fields[1] = &pgrp;
        fields[2] = &session;
        fields[16] = &threads;
        format!("{} ({}) {} {}\n", tid, name, state, fields.join(" "))
    };
    Some(text.into_bytes())
}

fn root_entries() -> impl Iterator<Item = (&'static str, u32, u8)> {
    super::PROC_FILES
        .iter()
        .enumerate()
        .map(|(i, name)| (*name, 100 + i as u32, 1))
        .chain([
            ("sys", 118, 2),
            ("sysvipc", 119, 2),
            ("self", 120, 7),
            ("thread-self", 121, 7),
        ])
}

fn fd_entries(pid: usize, files: &Files) -> Vec<(String, u32, u8)> {
    let mut list = alloc::vec![
        (String::from("."), 1400, 2),
        (String::from(".."), 1000 + pid as u32, 2),
    ];
    for fd in files.open_fds() {
        list.push((format!("{}", fd), 2000 + fd as u32, 7));
    }
    list
}

pub(super) fn entries(path: &str) -> Option<Vec<(String, u32, u8)>> {
    match path {
        "proc" => {
            let mut entries: Vec<_> = root_entries()
                .map(|(name, ino, kind)| (String::from(name), ino, kind))
                .collect();
            entries.extend(
                crate::task::process_ids()
                    .into_iter()
                    .map(|pid| (format!("{}", pid), 1000 + pid as u32, 2)),
            );
            return Some(entries);
        }
        "proc/sys" => {
            return Some(alloc::vec![
                (String::from("."), 200, 2),
                (String::from(".."), 1, 2),
                (String::from("kernel"), 201, 2),
                (String::from("fs"), 202, 2),
                (String::from("vm"), 203, 2),
            ]);
        }
        "proc/sys/kernel" => {
            return Some(alloc::vec![
                (String::from("."), 201, 2),
                (String::from(".."), 200, 2),
                (String::from("pid_max"), 210, 1),
                (String::from("threads-max"), 211, 1),
                (String::from("tainted"), 212, 1),
                (String::from("osrelease"), 213, 1),
                (String::from("ostype"), 214, 1),
                (String::from("ngroups_max"), 215, 1),
                (String::from("overflowuid"), 216, 1),
                (String::from("overflowgid"), 217, 1),
                (String::from("sched_rt_runtime_us"), 218, 1),
                (String::from("sched_rt_period_us"), 219, 1),
                (String::from("sched_latency_stats"), 220, 1),
                (String::from("qos_ablation"), 221, 1),
            ]);
        }
        "proc/sys/fs" => {
            return Some(alloc::vec![
                (String::from("."), 202, 2),
                (String::from(".."), 200, 2),
                (String::from("file-max"), 220, 1),
                (String::from("pipe-max-size"), 221, 1),
            ]);
        }
        "proc/sys/vm" => {
            return Some(alloc::vec![
                (String::from("."), 203, 2),
                (String::from(".."), 200, 2),
                (String::from("overcommit_memory"), 230, 1),
                (String::from("max_map_count"), 231, 1),
            ]);
        }
        "proc/sysvipc" => {
            return Some(alloc::vec![
                (String::from("."), 119, 2),
                (String::from(".."), 1, 2),
                (String::from("shm"), 240, 1),
                (String::from("sem"), 241, 1),
                (String::from("msg"), 242, 1),
            ]);
        }
        _ => {}
    }
    let (pid, raw_entry) = pid_path(path)?;
    let (tid, entry) = resolve_task_entry(pid, raw_entry)?;
    let process = crate::task::pid2process(pid)?;
    let inner = process.inner_exclusive_access();
    if raw_entry == "task" {
        let mut list = alloc::vec![
            (String::from("."), 1300, 2),
            (String::from(".."), 1000 + pid as u32, 2),
        ];
        for task in inner.tasks.iter().flatten() {
            if task.inner_exclusive_access().exit_code.is_none() {
                let tid = task.linux_tid();
                list.push((format!("{}", tid), 3000 + tid as u32, 2));
            }
        }
        return Some(list);
    }
    if entry == "fd" {
        let files = inner.tasks.iter().flatten().find(|task| task.linux_tid() == tid)?.files()?;
        drop(inner);
        return Some(fd_entries(pid, &files));
    }
    if !entry.is_empty() {
        return None;
    }
    let mut out: Vec<(String, u32, u8)> = PROCESS_DIRS
        .iter()
        .enumerate()
        .filter(|(_, name)| raw_entry.is_empty() || **name != "task")
        .map(|(i, name)| (String::from(*name), 1190 + i as u32, 2))
        .collect();
    out.extend(
        PROCESS_FILES
            .iter()
            .enumerate()
            .filter(|(_, name)| **name != "exe" || inner.executable.is_some())
            .filter(|(_, name)| {
                **name != "pagemap" || (raw_entry.is_empty()
                    && Arc::ptr_eq(&process, &crate::task::current_process()))
            })
            .map(|(i, name)| {
                (
                    String::from(*name),
                    1200 + i as u32,
                    if matches!(*name, "cwd" | "exe") { 7 } else { 1 },
                )
            }),
    );
    Some(out)
}
