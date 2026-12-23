//! 在宿主机上复用内核的 EXT4 读写与 PageCache 代码，块设备由普通镜像文件提供。

#![allow(dead_code)]

extern crate alloc;

use std::fs::{File as HostFile, OpenOptions};
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use hx_abi::{Errno, OpenFlags, SeekFrom, SysResult};
use hx_driver_core::BlockDevice;
use hx_vfs_core::{CacheAccess, CreateSpec, FileSystem, FileType, Inode, OpenFile, PageCacheView};
use mm::PhysPageNumExt;

mod drivers {
    pub mod block {
        use hx_driver_core::BlockDevice;
        use std::sync::{Arc, LazyLock};

        pub static BLOCK_DEVICE: LazyLock<Arc<dyn BlockDevice>> =
            LazyLock::new(|| Arc::new(crate::ImageDevice));
    }
}

mod config {
    pub const PAGE_SIZE: usize = 4096;
}

#[path = "../../../os/src/fs/qos.rs"]
mod qos;
mod fs {
    pub(crate) use super::qos;
}

mod mm {
    use crate::config::PAGE_SIZE;
    use hx_mm_types::PhysPageNum;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static LIVE_FRAMES: AtomicUsize = AtomicUsize::new(0);

    pub struct FrameTracker {
        pub ppn: PhysPageNum,
    }

    pub(crate) trait PhysPageNumExt {
        fn get_bytes_array(&self) -> &'static mut [u8];
        fn bytes_ptr(&self) -> *mut u8;
    }

    impl PhysPageNumExt for PhysPageNum {
        fn get_bytes_array(&self) -> &'static mut [u8] {
            unsafe { std::slice::from_raw_parts_mut(self.bytes_ptr(), PAGE_SIZE) }
        }

        fn bytes_ptr(&self) -> *mut u8 {
            self.0 as *mut u8
        }
    }

    pub unsafe fn copy_live_bytes(src: *const u8, dst: *mut u8, len: usize) {
        core::ptr::copy_nonoverlapping(src, dst, len);
    }

    pub fn frame_alloc() -> Option<FrameTracker> {
        let page = Box::into_raw(Box::new([0u8; PAGE_SIZE]));
        LIVE_FRAMES.fetch_add(1, Ordering::Relaxed);
        Some(FrameTracker {
            ppn: PhysPageNum(page as usize),
        })
    }

    #[derive(Clone, Copy)]
    pub(crate) struct Watermarks {
        pub min: usize,
        pub low: usize,
        pub high: usize,
    }

    pub(crate) fn total_frame_count() -> usize {
        0
    }

    pub(crate) fn free_frame_count() -> usize {
        0
    }

    pub(crate) fn watermarks() -> Watermarks {
        Watermarks {
            min: 64,
            low: 192,
            high: 384,
        }
    }

    pub fn live_frames() -> usize {
        LIVE_FRAMES.load(Ordering::Relaxed)
    }

    impl Drop for FrameTracker {
        fn drop(&mut self) {
            unsafe {
                drop(Box::from_raw(self.ppn.0 as *mut [u8; PAGE_SIZE]));
            }
            LIVE_FRAMES.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

#[path = "../../../os/src/fs/ext4.rs"]
mod ext4;
#[allow(deprecated)]
#[path = "../../../os/src/fs/opened.rs"]
mod opened;
use opened::{open_directory_dentry, open_regular};
#[path = "../../../os/src/fs/page_cache.rs"]
mod page_cache;
mod sync {
    pub use hx_sync::{IrqSpinLock, SleepMutex};
}

static DISK: OnceLock<HostFile> = OnceLock::new();
static SECTORS_READ: AtomicUsize = AtomicUsize::new(0);
static DEVICE_READS: AtomicUsize = AtomicUsize::new(0);

struct ImageDevice;

impl BlockDevice for ImageDevice {
    fn num_blocks(&self) -> u64 {
        DISK.get().unwrap().metadata().unwrap().len() / self.block_size() as u64
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn read_blocks(&self, block: u64, buf: &mut [u8]) -> SysResult<()> {
        SECTORS_READ.fetch_add(buf.len() / self.block_size(), Ordering::Relaxed);
        DEVICE_READS.fetch_add(1, Ordering::Relaxed);
        DISK.get()
            .unwrap()
            .read_exact_at(buf, block * self.block_size() as u64)
            .map_err(|_| Errno::EIO)
    }

    fn write_blocks(&self, _block: u64, _buf: &[u8]) -> SysResult<()> {
        Err(Errno::EROFS)
    }
}

struct RwFileDevice(HostFile);

impl BlockDevice for RwFileDevice {
    fn num_blocks(&self) -> u64 {
        self.0.metadata().unwrap().len() / self.block_size() as u64
    }

    fn is_read_only(&self) -> bool {
        false
    }

    fn read_blocks(&self, block: u64, buf: &mut [u8]) -> SysResult<()> {
        self.0
            .read_exact_at(buf, block * self.block_size() as u64)
            .map_err(|_| Errno::EIO)
    }

    fn write_blocks(&self, block: u64, buf: &[u8]) -> SysResult<()> {
        self.0
            .write_all_at(buf, block * self.block_size() as u64)
            .map_err(|_| Errno::EIO)
    }

    fn flush(&self) -> SysResult<()> {
        self.0.sync_all().map_err(|_| Errno::EIO)
    }
}

fn disk_inode(fs: &ext4::Ext4Fs, path: &str) -> ext4::Inode {
    let root = fs.root_dentry();
    let dentry = hx_vfs_core::resolve_path(&root, &root, path, true).expect("path not found in image");
    let ino = u32::try_from(dentry.inode().unwrap().ino()).unwrap();
    fs.inode(ino).expect("inode not found in image")
}

fn open_ro(fs: &ext4::Ext4Fs, inode: ext4::Inode) -> Arc<dyn OpenFile> {
    fs.open_inode(inode).open(None, OpenFlags::RDONLY).unwrap()
}

fn mapping_frame(file: &Arc<dyn OpenFile>, offset: usize) -> Arc<mm::FrameTracker> {
    let cache = file.inode().unwrap().page_cache().unwrap();
    let page = cache
        .get_or_load_page((offset / config::PAGE_SIZE) as u64, CacheAccess::Fault)
        .unwrap()
        .unwrap();
    let backing = page
        .backing()
        .as_any()
        .downcast_ref::<page_cache::FramePageBacking>()
        .unwrap();
    Arc::clone(backing.frame())
}

fn check_sequential_reads(file: &Arc<dyn OpenFile>, expected: &[u8]) {
    const REQUEST_SIZE: usize = 4096;
    const REQUESTS: usize = 8;
    let before = SECTORS_READ.load(Ordering::Relaxed);
    for chunk in expected.chunks_exact(REQUEST_SIZE).take(REQUESTS) {
        let mut data = [0; REQUEST_SIZE];
        assert_eq!(file.read(&mut data).unwrap(), data.len());
        assert_eq!(&data, chunk);
    }
    let sectors = SECTORS_READ.load(Ordering::Relaxed) - before;
    println!(
        "/dense: {} KiB read in {REQUESTS} requests, {sectors} sector reads",
        REQUEST_SIZE * REQUESTS / 1024
    );
    assert_eq!(sectors, REQUEST_SIZE * REQUESTS / 512);

    assert_eq!(file.seek(SeekFrom::Start(0)).unwrap(), 0);
    let before = SECTORS_READ.load(Ordering::Relaxed);
    let mut data = [0; REQUEST_SIZE];
    assert_eq!(file.read(&mut data).unwrap(), REQUEST_SIZE);
    assert_eq!(&data, &expected[..REQUEST_SIZE]);
    let sectors = SECTORS_READ.load(Ordering::Relaxed) - before;
    println!("/dense: one warm 4 KiB read, {sectors} sector reads");
    assert_eq!(sectors, 0);
}

fn check_read_ranges(file: &Arc<dyn OpenFile>, block_size: usize, expected: &[u8]) {
    let start = block_size - 13;
    let mut data = [0; 97];
    assert_eq!(file.seek(SeekFrom::Start(start as u64)).unwrap(), start);
    assert_eq!(file.read(&mut data).unwrap(), data.len());
    assert_eq!(&data, &expected[start..start + data.len()]);

    assert_eq!(file.read_at(0, &mut data).unwrap(), data.len());
    assert_eq!(&data, &expected[..data.len()]);

    let mut following = [0; 16];
    let pos = start + data.len();
    assert_eq!(file.read(&mut following).unwrap(), following.len());
    assert_eq!(&following, &expected[pos..pos + following.len()]);

    let start = expected.len() - 10;
    let mut tail = [0xa5; 32];
    assert_eq!(file.seek(SeekFrom::Start(start as u64)).unwrap(), start);
    assert_eq!(file.read(&mut tail).unwrap(), 10);
    assert_eq!(&tail[..10], &expected[start..]);
    assert_eq!(&tail[10..], &[0xa5; 22]);

    let before = SECTORS_READ.load(Ordering::Relaxed);
    assert_eq!(file.read(&mut []).unwrap(), 0);
    assert_eq!(file.read(&mut tail).unwrap(), 0);
    assert_eq!(
        SECTORS_READ.load(Ordering::Relaxed),
        before,
        "EOF or empty read did I/O"
    );
}

fn check_cache_sharing(fs: &Arc<ext4::Ext4Fs>, file: &Arc<dyn OpenFile>, expected: &[u8]) {
    const PAGE: usize = config::PAGE_SIZE;
    let other = open_ro(fs, disk_inode(fs, "/dense"));
    let before = SECTORS_READ.load(Ordering::Relaxed);
    let warmed_by_read = mapping_frame(file, 0);
    assert!(Arc::ptr_eq(&warmed_by_read, &mapping_frame(&other, 0)));
    assert_eq!(&warmed_by_read.ppn.get_bytes_array()[..], &expected[..PAGE]);
    assert_eq!(
        SECTORS_READ.load(Ordering::Relaxed) - before,
        0,
        "read -> mmap"
    );

    let offset = 8 * PAGE;
    let before = SECTORS_READ.load(Ordering::Relaxed);
    let warmed_by_mmap = mapping_frame(&other, offset);
    assert_eq!(SECTORS_READ.load(Ordering::Relaxed) - before, PAGE / 512);
    assert_eq!(file.seek(SeekFrom::Start(offset as u64)).unwrap(), offset);
    let mut data = [0; PAGE];
    let before = SECTORS_READ.load(Ordering::Relaxed);
    assert_eq!(file.read(&mut data).unwrap(), PAGE);
    assert_eq!(&data, warmed_by_mmap.ppn.get_bytes_array());
    assert_eq!(
        SECTORS_READ.load(Ordering::Relaxed) - before,
        0,
        "mmap -> read"
    );

    let other_fs = ext4::Ext4Fs::new().unwrap();
    let same_inode = disk_inode(&other_fs, "/dense");
    let separate_file = open_ro(&other_fs, same_inode);
    let separate = mapping_frame(&separate_file, 0);
    assert!(!Arc::ptr_eq(&separate, &warmed_by_read));
    println!("/dense: read -> mmap 0 sector reads, mmap -> read 0 sector reads");
}

fn check_cache_bound(file: &Arc<dyn OpenFile>) {
    const PAGE: usize = config::PAGE_SIZE;
    let cap = page_cache::CAPACITY;
    for index in 0..cap {
        let _ = mapping_frame(file, index * PAGE);
    }
    assert_eq!(mm::live_frames(), cap);
    let before = SECTORS_READ.load(Ordering::Relaxed);
    let _ = mapping_frame(file, 0);
    assert_eq!(SECTORS_READ.load(Ordering::Relaxed), before);
    let _ = mapping_frame(file, cap * PAGE);
    let _ = mapping_frame(file, 0);
    assert_eq!(SECTORS_READ.load(Ordering::Relaxed) - before, PAGE / 512);
    let _ = mapping_frame(file, page_cache::NUM_SHARDS * PAGE);
    assert_eq!(
        SECTORS_READ.load(Ordering::Relaxed) - before,
        2 * PAGE / 512
    );
    assert!(page_cache::statistics().refaults > 0);

    let pinned: Vec<_> = (0..cap)
        .map(|index| mapping_frame(file, index * PAGE))
        .collect();
    assert_eq!(mm::live_frames(), cap);
    let before_stats = page_cache::statistics();
    assert_eq!(before_stats.resident_pages, cap);
    assert_eq!(before_stats.pinned_pages, cap);
    assert!(!page_cache::reclaim_one());
    let before = SECTORS_READ.load(Ordering::Relaxed);
    for _ in 0..2 {
        let bypassed = mapping_frame(file, cap * PAGE);
        assert_eq!(mm::live_frames(), cap + 1);
        assert!(Arc::ptr_eq(&pinned[0], &mapping_frame(file, 0)));
        drop(bypassed);
    }
    assert_eq!(
        SECTORS_READ.load(Ordering::Relaxed) - before,
        2 * PAGE / 512
    );
    assert_eq!(page_cache::statistics().bypasses - before_stats.bypasses, 2);
    drop(pinned);
    assert_eq!(page_cache::statistics().pinned_pages, 0);
    assert!(page_cache::reclaim_one());
    assert_eq!(mm::live_frames(), cap - 1);
    assert_eq!(page_cache::statistics().resident_pages, cap - 1);
    assert_eq!(
        page_cache::statistics().evictions - before_stats.evictions,
        1
    );
    println!("/dense: {cap} cached frames, LRU / pinning / bypass / reclaim passed");
}

fn check_native(fs: &ext4::Ext4Fs, expected: &[u8]) {
    assert!(fs.is_read_only());
    let stat = fs.statfs().unwrap();
    assert_eq!(stat.f_type, 0xef53);
    assert_eq!(stat.f_bsize, fs.block_size as i64);
    assert_eq!(stat.f_blocks * fs.block_size as u64, 32 * 1024 * 1024);

    let root = fs.root_dentry();
    let root_inode = root.inode().unwrap();
    assert_eq!(root_inode.metadata().unwrap().kind, FileType::Directory);
    let directory = root_inode.clone().open(Some(root.clone()), OpenFlags::DIRECTORY).unwrap();
    assert_eq!(directory.read(&mut [0]), Err(Errno::EISDIR));
    assert!(root_inode.readdir(0).unwrap().iter().any(|entry| entry.name == "dense"));

    let link = root.lookup_child("dense_link").unwrap();
    assert_eq!(link.inode().unwrap().readlink_bytes().unwrap(), b"dense");
    let dentry = hx_vfs_core::resolve_path(&root, &root, "/dense_link", true).unwrap();
    let inode = dentry.inode().unwrap();
    assert_eq!(inode.metadata().unwrap().size, expected.len() as u64);
    assert_eq!(inode.clone().open(Some(dentry.clone()), OpenFlags::RDWR).err(), Some(Errno::EROFS));
    let file = inode.open(Some(dentry.clone()), OpenFlags::RDONLY).unwrap();
    assert!(Arc::ptr_eq(&dentry, &file.dentry().unwrap()));
    let mut contents = [0; 16];
    assert_eq!(file.read(&mut contents).unwrap(), contents.len());
    assert_eq!(&contents, &expected[..contents.len()]);
    assert_eq!(file.write(b"read-only"), Err(Errno::EBADF));
    assert_eq!(file.inode().unwrap().write_at(0, b"read-only"), Err(Errno::EROFS));
    println!("Native Ext4 directory, symlink, and read-only file open passed");
}

fn check_writable_roundtrip(image_path: &std::ffi::OsStr) {
    let rw_path = format!("{}.rw.img", image_path.to_str().unwrap());
    std::fs::copy(image_path, &rw_path).unwrap();
    let host_file = OpenOptions::new().read(true).write(true).open(&rw_path).unwrap();
    let dev: Arc<dyn BlockDevice> = Arc::new(RwFileDevice(host_file));
    let fs = ext4::Ext4Fs::mount_device_rw(Arc::clone(&dev), false).unwrap();
    assert!(!fs.is_read_only());

    let root = fs.root_dentry();
    let root_inode = root.inode().unwrap();
    let dir = root_inode
        .create("rw_dir", CreateSpec { kind: FileType::Directory, mode: 0o755, uid: 0, gid: 0, rdev: (0, 0) })
        .unwrap();
    let file_inode = dir
        .create("big.bin", CreateSpec { kind: FileType::Regular, mode: 0o644, uid: 0, gid: 0, rdev: (0, 0) })
        .unwrap();
    let j0_probe = b"J0 WriteRange lock-free submit probe";
    let j0_updated = ext4::txn::host_check_write_submission(
        &fs,
        u32::try_from(file_inode.ino()).unwrap(),
        0,
        j0_probe,
    )
    .unwrap();
    assert_eq!(j0_updated.size, j0_probe.len() as u64);
    let payload: Vec<u8> = (0..(64 * 1024 + 123)).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
    assert_eq!(file_inode.write_at(0, &payload).unwrap(), payload.len());
    file_inode.sync_data().unwrap();
    let _ = dir.symlink("sym", "big.bin").unwrap();
    dir.link("hard.bin", &file_inode).unwrap();
    fs.sync().unwrap();
    drop(file_inode);
    drop(dir);
    drop(root_inode);
    drop(root);
    drop(fs);

    // Remount and verify persistence
    let fs2 = ext4::Ext4Fs::mount_device_rw(dev, true).unwrap();
    let root2 = fs2.root_dentry();
    let dentry = hx_vfs_core::resolve_path(&root2, &root2, "/rw_dir/hard.bin", true).unwrap();
    let inode2 = dentry.inode().unwrap();
    assert_eq!(inode2.metadata().unwrap().size, payload.len() as u64);
    assert_eq!(inode2.metadata().unwrap().nlink, 2);
    let mut readback = vec![0u8; payload.len()];
    assert_eq!(inode2.read_at(0, &mut readback).unwrap(), payload.len());
    assert_eq!(readback, payload);
    drop(inode2);
    drop(dentry);
    drop(root2);
    drop(fs2);
    let _ = std::fs::remove_file(&rw_path);
    println!("Writable EXT4 persistence roundtrip passed ({} bytes)", payload.len());
}

fn check_redirty_during_writeback() {
    for batch in [true, false] {
        let fs_id = page_cache::new_fs_id();
        let cache = Arc::new_cyclic(|weak: &std::sync::Weak<page_cache::InodePageCache>| {
            let weak = weak.clone();
            let writes = AtomicUsize::new(0);
            page_cache::InodePageCache::new(fs_id, 1, |_, _| Ok(()))
                .with_flusher(move |index, snapshot| {
                    if writes.fetch_add(1, Ordering::Relaxed) == 0 {
                        assert_eq!(snapshot[0], 1);
                        let cache = weak.upgrade().unwrap();
                        assert!(cache.write_cached_page(index, 0, &[2], false)?);
                    } else {
                        assert_eq!(snapshot[0], 2);
                    }
                    Ok(())
                })
        });
        assert!(cache.write_cached_page(0, 0, &[1], false).unwrap());
        if batch {
            assert_eq!(cache.flush_dirty_batch(1), 1);
        } else {
            cache.flush_range(0, 1).unwrap();
        }
        assert_eq!(cache.flush_dirty_batch(1), 1, "write during writeback was lost");
        assert_eq!(cache.flush_dirty_batch(1), 0);
        page_cache::discard_fs(fs_id);
    }
    println!("Page-cache batch and range writeback preserve concurrent dirtying");
}

fn check_failed_page_load() {
    let key = page_cache::FilePageKey {
        fs: page_cache::new_fs_id(),
        inode: 1,
        index: 0,
    };
    let failed = page_cache::get_or_load(key, CacheAccess::Fault, |bytes| {
        bytes[0] = 1;
        Err(Errno::EIO)
    });
    assert_eq!(failed.err(), Some(Errno::EIO));
    assert!(page_cache::existing(key).is_none());
    let loaded = page_cache::get_or_load(key, CacheAccess::Fault, |bytes| {
        bytes[0] = 2;
        Ok(())
    })
    .unwrap()
    .unwrap();
    assert_eq!(loaded.ppn.get_bytes_array()[0], 2);
    page_cache::discard_fs(key.fs);
    println!("Page-cache load failure discards the placeholder and permits retry");
}

/// 回归：fsync/fdatasync 走 `sync_range(0, usize::MAX)`，必须把脏页真正写回。
fn check_fsync_full_range_persists(image_path: &std::ffi::OsStr) {
    let rw_path = format!("{}.fsync.img", image_path.to_str().unwrap());
    std::fs::copy(image_path, &rw_path).unwrap();
    let host_file = OpenOptions::new().read(true).write(true).open(&rw_path).unwrap();
    let dev: Arc<dyn BlockDevice> = Arc::new(RwFileDevice(host_file));
    let fs = ext4::Ext4Fs::mount_device_rw(Arc::clone(&dev), false).unwrap();
    let root = fs.root_dentry();
    let root_inode = root.inode().unwrap();
    let file_inode = root_inode
        .create("fsync_probe", CreateSpec { kind: FileType::Regular, mode: 0o644, uid: 0, gid: 0, rdev: (0, 0) })
        .unwrap();
    let payload: Vec<u8> = (0..(8 * 1024 + 37)).map(|i| ((i * 13 + 5) & 0xff) as u8).collect();
    assert_eq!(file_inode.write_at(0, &payload).unwrap(), payload.len());
    file_inode.sync_range(0, usize::MAX).unwrap();

    // 不 drop file_inode / fs；用新的挂载实例从磁盘读。
    let host_file2 = OpenOptions::new().read(true).write(true).open(&rw_path).unwrap();
    let dev2: Arc<dyn BlockDevice> = Arc::new(RwFileDevice(host_file2));
    let fs2 = ext4::Ext4Fs::mount_device_rw(dev2, true).unwrap();
    let root2 = fs2.root_dentry();
    let dentry2 = hx_vfs_core::resolve_path(&root2, &root2, "/fsync_probe", true).unwrap();
    let inode2 = dentry2.inode().unwrap();
    assert_eq!(inode2.metadata().unwrap().size, payload.len() as u64);
    let mut readback = vec![0u8; payload.len()];
    assert_eq!(inode2.read_at(0, &mut readback).unwrap(), payload.len());
    assert_eq!(readback, payload);

    drop(inode2);
    drop(dentry2);
    drop(root2);
    drop(fs2);
    drop(file_inode);
    drop(root_inode);
    drop(root);
    drop(fs);
    let _ = std::fs::remove_file(&rw_path);
    println!("fsync full-range persistence passed ({} bytes)", payload.len());
}


/// 回归：metadata-stable 原位覆盖走提交任务内联数据写路径，不改 inode 元数据。
fn check_inline_inplace_flush_persists(image_path: &std::ffi::OsStr) {
    let rw_path = format!("{}.inline.img", image_path.to_str().unwrap());
    std::fs::copy(image_path, &rw_path).unwrap();
    let host_file = OpenOptions::new().read(true).write(true).open(&rw_path).unwrap();
    let dev: Arc<dyn BlockDevice> = Arc::new(RwFileDevice(host_file));
    let fs = ext4::Ext4Fs::mount_device_rw(Arc::clone(&dev), false).unwrap();
    let root = fs.root_dentry();
    let root_inode = root.inode().unwrap();
    let file_inode = root_inode
        .create("inline_probe", CreateSpec { kind: FileType::Regular, mode: 0o644, uid: 0, gid: 0, rdev: (0, 0) })
        .unwrap();
    let first = vec![0x31u8; config::PAGE_SIZE];
    let second: Vec<u8> = (0..config::PAGE_SIZE).map(|i| ((i * 7 + 9) & 0xff) as u8).collect();
    assert_eq!(file_inode.write_at(0, &first).unwrap(), first.len());
    file_inode.sync_range(0, usize::MAX).unwrap();
    // Same size, full-page, already-mapped overwrite: eligible inline.
    assert_eq!(file_inode.write_at(0, &second).unwrap(), second.len());
    let ext_inode = file_inode.as_any().downcast_ref::<ext4::Ext4Inode>().unwrap();
    assert!(ext_inode.try_inline_flush_for_test(0, u64::MAX).unwrap());
    assert_eq!(page_cache::dirty_total_pages(), 0);
    file_inode.sync_range(0, usize::MAX).unwrap();

    // Partial overwrite: only the first 512-byte sector is dirty and must be
    // written; the rest of the page must remain byte-for-byte unchanged.
    let mut third = second.clone();
    for byte in &mut third[..256] {
        *byte = 0xA5;
    }
    assert_eq!(file_inode.write_at(0, &third[..256]).unwrap(), 256);
    assert!(ext_inode.try_inline_flush_for_test(0, u64::MAX).unwrap());
    assert_eq!(page_cache::dirty_total_pages(), 0);
    file_inode.sync_range(0, usize::MAX).unwrap();

    let host_file2 = OpenOptions::new().read(true).write(true).open(&rw_path).unwrap();
    let dev2: Arc<dyn BlockDevice> = Arc::new(RwFileDevice(host_file2));
    let fs2 = ext4::Ext4Fs::mount_device_rw(dev2, true).unwrap();
    let root2 = fs2.root_dentry();
    let dentry2 = hx_vfs_core::resolve_path(&root2, &root2, "/inline_probe", true).unwrap();
    let inode2 = dentry2.inode().unwrap();
    assert_eq!(inode2.metadata().unwrap().size, third.len() as u64);
    let mut readback = vec![0u8; third.len()];
    assert_eq!(inode2.read_at(0, &mut readback).unwrap(), readback.len());
    assert_eq!(readback, third);

    drop(inode2);
    drop(dentry2);
    drop(root2);
    drop(fs2);
    drop(file_inode);
    drop(root_inode);
    drop(root);
    drop(fs);
    let _ = std::fs::remove_file(&rw_path);
    println!("metadata-stable inline in-place flush persisted ({} bytes)", second.len());
}

/// 回归：inline 快速路径对形状不满足的写返回 false（不清理 dirty、不写数据），
/// 回退原事务 owner 后数据仍能完整持久化。
fn check_inline_fallback_shapes(image_path: &std::ffi::OsStr) {
    let rw_path = format!("{}.inline-shapes.img", image_path.to_str().unwrap());
    std::fs::copy(image_path, &rw_path).unwrap();
    let host_file = OpenOptions::new().read(true).write(true).open(&rw_path).unwrap();
    let dev: Arc<dyn BlockDevice> = Arc::new(RwFileDevice(host_file));
    let fs = ext4::Ext4Fs::mount_device_rw(Arc::clone(&dev), false).unwrap();
    let root = fs.root_dentry();
    let root_inode = root.inode().unwrap();
    let mk = |name: &str| -> Arc<dyn Inode> {
        root_inode
            .create(name, CreateSpec { kind: FileType::Regular, mode: 0o644, uid: 0, gid: 0, rdev: (0, 0) })
            .unwrap()
    };
    let force_fallback = |inode: &Arc<dyn Inode>| {
        let ext = inode.as_any().downcast_ref::<ext4::Ext4Inode>().unwrap();
        assert!(!ext.try_inline_flush_for_test(0, u64::MAX).unwrap());
    };

    // 1) Tail length < page: file_size is not a full 4 KiB page.
    let small = mk("inline_small");
    let small_data = vec![0x33u8; 256];
    assert_eq!(small.write_at(0, &small_data).unwrap(), small_data.len());
    force_fallback(&small);
    assert!(page_cache::dirty_total_pages() > 0, "fallback must leave dirty state");
    small.sync_range(0, usize::MAX).unwrap();

    // 2) Sparse hole: the dirty page exists but its block is not mapped.
    let hole = mk("inline_hole");
    hole.truncate(4096).unwrap();
    let hole_data = vec![0x44u8; 256];
    assert_eq!(hole.write_at(0, &hole_data).unwrap(), hole_data.len());
    force_fallback(&hole);
    hole.sync_range(0, usize::MAX).unwrap();

    // 3) More than eight dirty pages in one inode.
    let many = mk("inline_many");
    let base = vec![0x11u8; 10 * config::PAGE_SIZE];
    many.truncate(base.len()).unwrap();
    assert_eq!(many.write_at(0, &base).unwrap(), base.len());
    many.sync_range(0, usize::MAX).unwrap();
    let mut changed = base.clone();
    changed[..9 * config::PAGE_SIZE].fill(0x22);
    assert_eq!(many.write_at(0, &changed).unwrap(), changed.len());
    force_fallback(&many);
    many.sync_range(0, usize::MAX).unwrap();

    // Reopen read-only and verify every shape was persisted by the fallback.
    let host_file2 = OpenOptions::new().read(true).write(true).open(&rw_path).unwrap();
    let dev2: Arc<dyn BlockDevice> = Arc::new(RwFileDevice(host_file2));
    let fs2 = ext4::Ext4Fs::mount_device_rw(dev2, true).unwrap();
    let root2 = fs2.root_dentry();
    let open_ro = |name: &str| -> Arc<dyn Inode> {
        let d = hx_vfs_core::resolve_path(&root2, &root2, name, true).unwrap();
        d.inode().unwrap()
    };
    let mut small_got = vec![0u8; small_data.len()];
    assert_eq!(open_ro("/inline_small").read_at(0, &mut small_got).unwrap(), small_got.len());
    assert_eq!(small_got, small_data);
    let mut hole_got = vec![0u8; hole_data.len()];
    assert_eq!(open_ro("/inline_hole").read_at(0, &mut hole_got).unwrap(), hole_got.len());
    assert_eq!(hole_got, hole_data);
    let mut many_got = vec![0u8; changed.len()];
    assert_eq!(open_ro("/inline_many").read_at(0, &mut many_got).unwrap(), many_got.len());
    assert_eq!(many_got, changed);

    drop(root2);
    drop(fs2);
    drop(many);
    drop(hole);
    drop(small);
    drop(root_inode);
    drop(root);
    drop(fs);
    let _ = std::fs::remove_file(&rw_path);
    println!("metadata-stable inline fallback shapes persisted (tail/hole/>8 pages)");
}

/// 回归：脏页不经过 fsync，仅由后台回写批次写入真实 ext4 数据块。
fn check_background_writeback_persists(image_path: &std::ffi::OsStr) {
    let rw_path = format!("{}.bg-wb.img", image_path.to_str().unwrap());
    std::fs::copy(image_path, &rw_path).unwrap();
    let host_file = OpenOptions::new().read(true).write(true).open(&rw_path).unwrap();
    let dev: Arc<dyn BlockDevice> = Arc::new(RwFileDevice(host_file));
    let fs = ext4::Ext4Fs::mount_device_rw(Arc::clone(&dev), false).unwrap();
    let root = fs.root_dentry();
    let root_inode = root.inode().unwrap();
    let file_inode = root_inode
        .create("bg_wb_probe", CreateSpec { kind: FileType::Regular, mode: 0o644, uid: 0, gid: 0, rdev: (0, 0) })
        .unwrap();
    let payload: Vec<u8> = (0..(16 * 1024 + 37)).map(|i| ((i * 17 + 3) & 0xff) as u8).collect();
    assert_eq!(file_inode.write_at(0, &payload).unwrap(), payload.len());
    let dirty = page_cache::dirty_total_pages();
    assert!(dirty > 0, "write did not leave dirty cached pages");
    assert_eq!(
        page_cache::dirty_foreground_pages(),
        dirty,
        "host writer did not produce Normal-class dirty pages"
    );
    assert_eq!(page_cache::dirty_background_pages(), 0);
    assert_eq!(page_cache::dirty_critical_pages(), 0);
    let flushed = page_cache::background_writeback_step(64);
    assert!(flushed >= 4, "background step flushed only {flushed} pages");
    assert_eq!(page_cache::dirty_total_pages(), 0, "background step left dirty pages");
    // Metadata is synced by the filesystem; data must already be on disk from the step above.
    fs.sync().unwrap();

    let host_file2 = OpenOptions::new().read(true).write(true).open(&rw_path).unwrap();
    let dev2: Arc<dyn BlockDevice> = Arc::new(RwFileDevice(host_file2));
    let fs2 = ext4::Ext4Fs::mount_device_rw(dev2, true).unwrap();
    let root2 = fs2.root_dentry();
    let dentry2 = hx_vfs_core::resolve_path(&root2, &root2, "/bg_wb_probe", true).unwrap();
    let inode2 = dentry2.inode().unwrap();
    assert_eq!(inode2.metadata().unwrap().size, payload.len() as u64);
    let mut readback = vec![0u8; payload.len()];
    assert_eq!(inode2.read_at(0, &mut readback).unwrap(), payload.len());
    assert_eq!(readback, payload);

    drop(inode2);
    drop(dentry2);
    drop(root2);
    drop(fs2);
    drop(file_inode);
    drop(root_inode);
    drop(root);
    drop(fs);
    let _ = std::fs::remove_file(&rw_path);
    println!("background EXT4 page writeback persistence passed ({} bytes)", payload.len());
}

/// 回归：连续物理块的大读必须合并为较大的块设备请求，而不是逐块 4 KiB 提交。
fn check_io_coalescing(fs: &ext4::Ext4Fs, inode: &ext4::Inode) {
    let mut buf = vec![0u8; 64 * 1024];
    let before = DEVICE_READS.load(Ordering::Relaxed);
    assert_eq!(fs.read_file_at(inode, 0, &mut buf), buf.len());
    let requests = DEVICE_READS.load(Ordering::Relaxed) - before;
    assert_eq!(requests, 1, "expected one coalesced 64 KiB read request, got {requests}");
    println!("/dense: 64 KiB coalesced into {requests} device request");
}


/// Dirty-page owner class, quota and background writeback behavior.
fn check_dirty_qos() {
    use fs::qos::IoClass;

    assert_eq!(page_cache::dirty_total_pages(), 0, "dirty counters must start clean");
    let flushes = Arc::new(AtomicUsize::new(0));
    let flush_counter = Arc::clone(&flushes);
    let fs_id = page_cache::new_fs_id();
    let cache = Arc::new(
        page_cache::InodePageCache::new(fs_id, 77, |_, bytes| {
            bytes.fill(0);
            Ok(())
        })
        .with_flusher(move |_, _| {
            flush_counter.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }),
    );
    page_cache::register_inode_cache(&cache);

    let budget = page_cache::dirty_budget();
    let reserve = page_cache::critical_dirty_reserve();
    let limit = page_cache::background_dirty_limit();
    let noncritical_limit = budget - reserve;
    assert_eq!(reserve, budget / 8);
    assert_eq!(limit, noncritical_limit);
    assert_eq!(reserve * 8, budget);

    // Owner class is last-writer-wins within one dirty epoch. A Critical write
    // upgrades a Background/Normal page, while a later lower-class overwrite
    // is charged to the lower class' quota (no stale Critical reservation).
    let downgrades_before = fs::qos::dirty_owner_downgrades();
    cache.write_cached_page_class(0, 0, &[1], true, IoClass::Background).unwrap();
    assert_eq!(page_cache::dirty_background_pages(), 1);
    assert_eq!(page_cache::dirty_foreground_pages(), 0);
    assert_eq!(page_cache::dirty_critical_pages(), 0);
    cache.write_cached_page_class(0, 0, &[2], true, IoClass::Normal).unwrap();
    assert_eq!(page_cache::dirty_background_pages(), 0);
    assert_eq!(page_cache::dirty_foreground_pages(), 1);
    assert_eq!(page_cache::dirty_critical_pages(), 0);
    cache.write_cached_page_class(0, 0, &[3], true, IoClass::Background).unwrap();
    assert_eq!(page_cache::dirty_foreground_pages(), 0, "Background should take ownership");
    assert_eq!(page_cache::dirty_background_pages(), 1);
    assert_eq!(page_cache::dirty_critical_pages(), 0);
    cache.write_cached_page_class(0, 0, &[4], true, IoClass::Critical).unwrap();
    assert_eq!(page_cache::dirty_background_pages(), 0);
    assert_eq!(page_cache::dirty_foreground_pages(), 0);
    assert_eq!(page_cache::dirty_critical_pages(), 1);
    cache.write_cached_page_class(0, 0, &[5], true, IoClass::Normal).unwrap();
    assert_eq!(page_cache::dirty_critical_pages(), 0, "Normal must not keep Critical quota");
    assert_eq!(page_cache::dirty_foreground_pages(), 1);
    cache.write_cached_page_class(0, 0, &[6], true, IoClass::Background).unwrap();
    assert_eq!(page_cache::dirty_critical_pages(), 0);
    assert_eq!(page_cache::dirty_background_pages(), 1, "Background must be charged to its own cap");
    assert_eq!(page_cache::dirty_foreground_pages(), 0);
    assert_eq!(
        fs::qos::dirty_owner_downgrades() - downgrades_before,
        3,
        "three lower-class overwrites should be counted as owner downgrades"
    );

    cache.write_cached_page_class(1, 0, &[7], true, IoClass::Background).unwrap();
    assert_eq!(page_cache::dirty_background_pages(), 2);
    cache.write_cached_page_class(1, 0, &[8], true, IoClass::Normal).unwrap();
    assert_eq!(page_cache::dirty_background_pages(), 1);
    assert_eq!(page_cache::dirty_foreground_pages(), 1);
    cache.write_cached_page_class(1, 0, &[9], true, IoClass::Background).unwrap();
    assert_eq!(page_cache::dirty_foreground_pages(), 0);
    assert_eq!(page_cache::dirty_background_pages(), 2);
    cache.flush_range(0, u64::MAX).unwrap();
    assert_eq!(page_cache::dirty_total_pages(), 0);
    // A cleaned page has no memory of its old owner: the next write starts a
    // fresh dirty epoch and is charged to the new writer's class.
    cache.write_cached_page_class(0, 0, &[11], true, IoClass::Normal).unwrap();
    assert_eq!(page_cache::dirty_background_pages(), 0);
    assert_eq!(page_cache::dirty_foreground_pages(), 1);
    assert_eq!(page_cache::dirty_critical_pages(), 0);
    cache.flush_range(0, u64::MAX).unwrap();
    assert_eq!(page_cache::dirty_total_pages(), 0);

    // Background writes self-throttle at the background cap and never flush a
    // Critical or Normal dirty page.
    cache.write_cached_page_class(1000, 0, &[10], true, IoClass::Critical).unwrap();
    assert_eq!(page_cache::dirty_critical_pages(), 1);
    for index in 0..(limit as u64 + 2) {
        cache
            .write_cached_page_class(2000 + index, 0, &[index as u8], true, IoClass::Background)
            .unwrap();
    }
    assert!(
        page_cache::dirty_background_pages() <= limit,
        "background dirty {} exceeded cap {limit}",
        page_cache::dirty_background_pages()
    );
    assert_eq!(page_cache::dirty_foreground_pages(), 0);
    assert_eq!(
        page_cache::dirty_critical_pages(),
        1,
        "background throttle flushed the Critical page"
    );
    cache.flush_range(0, u64::MAX).unwrap();
    assert_eq!(page_cache::dirty_total_pages(), 0);

    // A Normal writer at the non-critical limit evicts Background pages first
    // and never flushes Critical pages.
    for i in 0..limit as u64 {
        cache
            .write_cached_page_class(100 + i, 0, &[1], true, IoClass::Background)
            .unwrap();
    }
    assert_eq!(page_cache::dirty_background_pages(), limit);
    cache.write_cached_page_class(900, 0, &[3], true, IoClass::Critical).unwrap();
    let normal_fill = noncritical_limit - limit;
    for i in 0..normal_fill as u64 {
        cache
            .write_cached_page_class(4000 + i, 0, &[2], true, IoClass::Normal)
            .unwrap();
    }
    assert_eq!(
        page_cache::dirty_background_pages(),
        limit,
        "Normal writer evicted Background below the fill level"
    );
    assert_eq!(page_cache::dirty_foreground_pages(), normal_fill);
    assert_eq!(page_cache::dirty_critical_pages(), 1);
    cache.write_cached_page_class(400, 0, &[4], true, IoClass::Normal).unwrap();
    assert_eq!(
        page_cache::dirty_background_pages(),
        limit - 1,
        "Normal writer did not evict a Background page first"
    );
    assert_eq!(
        page_cache::dirty_foreground_pages(),
        normal_fill + 1,
        "Normal writer flushed a Normal page while Background was available"
    );
    assert_eq!(
        page_cache::dirty_critical_pages(),
        1,
        "Normal writer flushed a Critical page"
    );
    assert_eq!(page_cache::dirty_total_pages(), noncritical_limit + 1);
    cache.flush_range(0, u64::MAX).unwrap();
    assert_eq!(page_cache::dirty_total_pages(), 0);

    // A Critical writer may fill the full budget (including the reserve) and
    // evicts Background pages before Normal pages.
    for i in 0..limit as u64 {
        cache
            .write_cached_page_class(100 + i, 0, &[1], true, IoClass::Background)
            .unwrap();
    }
    for i in 0..normal_fill as u64 {
        cache
            .write_cached_page_class(4000 + i, 0, &[2], true, IoClass::Normal)
            .unwrap();
    }
    for i in 0..reserve as u64 {
        cache
            .write_cached_page_class(500 + i, 0, &[5], true, IoClass::Critical)
            .unwrap();
    }
    assert_eq!(page_cache::dirty_background_pages(), limit);
    assert_eq!(page_cache::dirty_foreground_pages(), normal_fill);
    assert_eq!(page_cache::dirty_critical_pages(), reserve);
    assert_eq!(page_cache::dirty_total_pages(), budget);
    // Drop the global LRU copy; the dirty pages stay pinned by the inode
    // tracker, so the overflow below exercises the class quota itself.
    page_cache::discard_fs(fs_id);
    cache.write_cached_page_class(600, 0, &[6], true, IoClass::Critical).unwrap();
    assert_eq!(
        page_cache::dirty_background_pages(),
        limit - 1,
        "Critical writer did not evict a Background page first"
    );
    assert_eq!(page_cache::dirty_foreground_pages(), normal_fill);
    assert_eq!(page_cache::dirty_critical_pages(), reserve + 1);
    assert_eq!(page_cache::dirty_total_pages(), budget);
    cache.flush_range(0, u64::MAX).unwrap();
    assert_eq!(page_cache::dirty_total_pages(), 0);

    // With no Background pages, a Critical writer evicts Normal pages before
    // its own Critical pages.
    for i in 0..noncritical_limit as u64 {
        cache
            .write_cached_page_class(700 + i, 0, &[7], true, IoClass::Normal)
            .unwrap();
    }
    for i in 0..reserve as u64 {
        cache
            .write_cached_page_class(500 + i, 0, &[5], true, IoClass::Critical)
            .unwrap();
    }
    assert_eq!(page_cache::dirty_background_pages(), 0);
    assert_eq!(page_cache::dirty_foreground_pages(), noncritical_limit);
    assert_eq!(page_cache::dirty_critical_pages(), reserve);
    assert_eq!(page_cache::dirty_total_pages(), budget);
    page_cache::discard_fs(fs_id);
    cache.write_cached_page_class(600, 0, &[6], true, IoClass::Critical).unwrap();
    assert_eq!(page_cache::dirty_foreground_pages(), noncritical_limit - 1);
    assert_eq!(
        page_cache::dirty_critical_pages(),
        reserve + 1,
        "Critical writer flushed its own class before Normal"
    );
    assert_eq!(page_cache::dirty_total_pages(), budget);
    cache.flush_range(0, u64::MAX).unwrap();
    assert_eq!(page_cache::dirty_total_pages(), 0);

    // Critical pages are evicted last: overflowing a Critical-only cache
    // stays within the full budget by evicting Critical pages only.
    for i in 0..(budget + 1) as u64 {
        if i as usize == budget {
            page_cache::discard_fs(fs_id);
        }
        cache
            .write_cached_page_class(700 + i, 0, &[8], true, IoClass::Critical)
            .unwrap();
    }
    assert_eq!(page_cache::dirty_background_pages(), 0);
    assert_eq!(page_cache::dirty_foreground_pages(), 0);
    assert_eq!(page_cache::dirty_critical_pages(), budget);
    assert_eq!(page_cache::dirty_total_pages(), budget);
    cache.flush_range(0, u64::MAX).unwrap();
    assert_eq!(page_cache::dirty_total_pages(), 0);

    // The background worker pass drains Background, then Normal, then Critical.
    let flushes_before = flushes.load(Ordering::Relaxed);
    for i in 0..3u64 {
        cache
            .write_cached_page_class(500 + i, 0, &[3], true, IoClass::Background)
            .unwrap();
    }
    for i in 0..2u64 {
        cache
            .write_cached_page_class(600 + i, 0, &[4], true, IoClass::Normal)
            .unwrap();
    }
    cache.write_cached_page_class(700, 0, &[5], true, IoClass::Critical).unwrap();
    assert_eq!(page_cache::dirty_background_pages(), 3);
    assert_eq!(page_cache::dirty_foreground_pages(), 2);
    assert_eq!(page_cache::dirty_critical_pages(), 1);
    assert_eq!(page_cache::background_writeback_step(3), 3);
    assert_eq!(page_cache::dirty_background_pages(), 0);
    assert_eq!(page_cache::dirty_foreground_pages(), 2);
    assert_eq!(page_cache::dirty_critical_pages(), 1);
    assert_eq!(page_cache::background_writeback_step(2), 2);
    assert_eq!(page_cache::dirty_foreground_pages(), 0);
    assert_eq!(page_cache::dirty_critical_pages(), 1);
    assert_eq!(page_cache::background_writeback_step(1), 1);
    assert_eq!(page_cache::dirty_total_pages(), 0);
    assert_eq!(flushes.load(Ordering::Relaxed) - flushes_before, 6);
    page_cache::discard_fs(fs_id);
    drop(cache);
    println!("Page-cache dirty classes, quotas and background writeback passed");
}

/// WP1 ablation switches and their host-observable boundaries.
fn check_qos_ablation() {
    use fs::qos::{self, IoClass};
    use std::sync::Mutex;

    assert_eq!(qos::ablation_mask(), 0, "host tests must start with the full mechanism");
    assert!(!qos::set_ablation_mask(0b10000), "unknown ablation bits must be rejected");
    assert_eq!(qos::ablation_mask(), 0);

    let order = Arc::new(Mutex::new(Vec::<u64>::new()));
    let order_log = Arc::clone(&order);
    let fs_id = page_cache::new_fs_id();
    let cache = Arc::new(
        page_cache::InodePageCache::new(fs_id, 91, |_, bytes| {
            bytes.fill(0);
            Ok(())
        })
        .with_flusher(move |index, _| {
            order_log.lock().unwrap().push(index);
            Ok(())
        }),
    );
    page_cache::register_inode_cache(&cache);
    assert_eq!(page_cache::dirty_total_pages(), 0);

    // Only the dirty layer is off: CPU/block bits remain enabled.
    assert!(qos::set_ablation_mask(qos::ABLATE_DIRTY_QOS));
    assert_eq!(qos::ablation_mask(), qos::ABLATE_DIRTY_QOS);
    assert!(qos::dirty_class_enabled() == false);
    assert!(qos::block_class_enabled());
    assert!(qos::cpu_class_enabled());

    let limit = page_cache::background_dirty_limit();
    let budget = page_cache::dirty_budget();
    // With the dirty layer ablated Background is no longer capped at budget/4.
    for i in 0..(limit + 10) as u64 {
        cache.write_cached_page_class(i, 0, &[i as u8], true, IoClass::Background).unwrap();
    }
    assert_eq!(page_cache::dirty_background_pages(), limit + 10);
    assert!(page_cache::dirty_background_pages() > limit);
    // ... but the fallback global budget still bounds dirty memory.
    for i in ((limit + 10) as u64)..((budget + 5) as u64) {
        cache.write_cached_page_class(i, 0, &[i as u8], true, IoClass::Background).unwrap();
    }
    assert!(
        page_cache::dirty_total_pages() <= budget,
        "ablated dirty layer must still enforce the global budget: {} > {budget}",
        page_cache::dirty_total_pages()
    );
    cache.flush_range(0, u64::MAX).unwrap();
    assert_eq!(page_cache::dirty_total_pages(), 0);
    assert!(!order.lock().unwrap().is_empty());

    // No class ordering: pages come back in page-index order regardless of
    // the writer classes Background(50), Normal(10), Critical(30).
    order.lock().unwrap().clear();
    cache.write_cached_page_class(50, 0, &[1], true, IoClass::Background).unwrap();
    cache.write_cached_page_class(10, 0, &[2], true, IoClass::Normal).unwrap();
    cache.write_cached_page_class(30, 0, &[3], true, IoClass::Critical).unwrap();
    assert_eq!(page_cache::background_writeback_step(1), 1);
    assert_eq!(*order.lock().unwrap(), vec![10]);
    assert_eq!(page_cache::background_writeback_step(2), 2);
    assert_eq!(*order.lock().unwrap(), vec![10, 30, 50]);
    assert_eq!(page_cache::dirty_total_pages(), 0);

    // Re-enable everything: class-ordered background writeback drains
    // Background before Normal before Critical again.
    assert!(qos::set_ablation_mask(0));
    order.lock().unwrap().clear();
    cache.write_cached_page_class(50, 0, &[1], true, IoClass::Background).unwrap();
    cache.write_cached_page_class(10, 0, &[2], true, IoClass::Normal).unwrap();
    cache.write_cached_page_class(30, 0, &[3], true, IoClass::Critical).unwrap();
    assert_eq!(page_cache::background_writeback_step(3), 3);
    assert_eq!(*order.lock().unwrap(), vec![50, 10, 30]);
    assert_eq!(page_cache::dirty_total_pages(), 0);
    // H4 independent bit3: dirty reservation/class order stay enabled while
    // fsync foreground priority is disabled (background batch holds reservation).
    assert!(qos::set_ablation_mask(qos::ABLATE_FSYNC_PRIORITY));
    assert!(qos::dirty_class_enabled());
    assert!(!qos::fsync_priority_enabled());
    assert!(qos::set_ablation_mask(0));
    assert!(qos::fsync_priority_enabled());

    // Block-layer ablation only flattens the scheduling class and request cap;
    // class derivation itself is still available to the dirty layer.
    assert!(qos::set_ablation_mask(qos::ABLATE_BLOCK_QOS));
    assert!(qos::block_class_enabled() == false);
    assert_eq!(qos::block_sched_class(IoClass::Critical, qos::block_class_enabled()), IoClass::Normal);
    assert_eq!(qos::max_request_bytes(IoClass::Background), qos::FOREGROUND_MAX_REQUEST);
    assert!(qos::set_ablation_mask(0));
    assert_eq!(qos::max_request_bytes(IoClass::Background), qos::BACKGROUND_MAX_REQUEST);

    page_cache::discard_fs(fs_id);
    drop(cache);
    println!("QoS per-layer ablation switches and global fallback passed");
}

#[test]
#[cfg(not(feature = "page_cache_none"))]
fn page_cache_writeback_and_load_failure() {
    check_redirty_during_writeback();
    check_failed_page_load();
    check_dirty_qos();
}

/// Deterministic J0 bounds, ordering, barrier, result-wakeup and duplicate
/// completion checks run by the host probe (no kernel scheduler required).
fn check_txn_queue() {
    use ext4::txn::{JobKind, JobResult, JobValue, TxnQueue};
    use hx_sync::{PollEvents, WakeCallback};
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    fn dummy_job(queue: &TxnQueue, class: fs::qos::IoClass) -> Arc<JobResult> {
        let result = Arc::new(JobResult::new());
        let job = JobKind::WriteRange {
            storage: std::sync::Weak::<ext4::Ext4Storage>::new(),
            ino: 0,
            offset: 0,
            data: Box::new([]),
        };
        assert!(queue.try_submit(class, job, Arc::clone(&result)).is_some());
        result
    }

    fn wait_completed(result: &JobResult) {
        assert!(matches!(result.value(), Some(Ok(JobValue::Inode(_))) | Some(Err(_))));
    }

    let q = TxnQueue::with_capacity(8);
    let normal = dummy_job(&q, fs::qos::IoClass::Normal);
    let background = dummy_job(&q, fs::qos::IoClass::Background);
    let critical = dummy_job(&q, fs::qos::IoClass::Critical);
    assert!(q.run_one());
    assert!(critical.is_complete(), "Critical job did not overtake queued older classes");
    assert!(!normal.is_complete() && !background.is_complete());
    wait_completed(&critical);
    assert!(q.run_one());
    assert!(normal.is_complete());
    assert!(!background.is_complete());
    assert!(q.run_one());
    assert!(background.is_complete());

    // Fairness: a queued Background job cannot be starved by a continuous
    // Critical stream; it runs after at most four foreground dispatches.
    let q = TxnQueue::with_capacity(16);
    let bg = dummy_job(&q, fs::qos::IoClass::Background);
    let crits: Vec<_> = (0..8)
        .map(|_| dummy_job(&q, fs::qos::IoClass::Critical))
        .collect();
    let mut before_bg = 0usize;
    while !bg.is_complete() {
        assert!(q.run_one());
        if !bg.is_complete() {
            before_bg += 1;
        }
    }
    assert!(
        before_bg <= 4,
        "Background job was starved for {before_bg} foreground jobs"
    );
    assert_eq!(crits.iter().filter(|job| job.is_complete()).count(), before_bg);
    while q.run_one() {}

    // Barrier drains every older job in strict order, independent of class.
    let q = TxnQueue::with_capacity(8);
    let a = dummy_job(&q, fs::qos::IoClass::Background);
    let f1_result = Arc::new(JobResult::new());
    assert!(q
        .try_submit(
            fs::qos::IoClass::Critical,
            JobKind::Barrier { storage: None, ino: 1 },
            Arc::clone(&f1_result),
        )
        .is_some());
    let c = dummy_job(&q, fs::qos::IoClass::Normal);
    let f2_result = Arc::new(JobResult::new());
    assert!(q
        .try_submit(
            fs::qos::IoClass::Critical,
            JobKind::Barrier { storage: None, ino: 1 },
            Arc::clone(&f2_result),
        )
        .is_some());
    for expected in [
        &a,
        &f1_result,
        &c,
        &f2_result,
    ] {
        assert!(q.run_one());
        assert!(expected.is_complete());
    }
    assert!(!q.run_one());

    // Per-inode barriers do not head-of-line block unrelated inodes, while a
    // same-inode job accepted after the barrier stays behind it.
    let q = TxnQueue::with_capacity(8);
    let unrelated_result = Arc::new(JobResult::new());
    let unrelated_job = JobKind::WriteRange {
        storage: std::sync::Weak::<ext4::Ext4Storage>::new(),
        ino: 2,
        offset: 0,
        data: Box::new([]),
    };
    assert!(q
        .try_submit(
            fs::qos::IoClass::Background,
            unrelated_job,
            Arc::clone(&unrelated_result),
        )
        .is_some());
    let inode_barrier = Arc::new(JobResult::new());
    assert!(q
        .try_submit(
            fs::qos::IoClass::Critical,
            JobKind::Barrier {
                storage: Some(std::sync::Weak::<ext4::Ext4Storage>::new()),
                ino: 1,
            },
            Arc::clone(&inode_barrier),
        )
        .is_some());
    let same_inode_after = Arc::new(JobResult::new());
    let same_inode_job = JobKind::WriteRange {
        storage: std::sync::Weak::<ext4::Ext4Storage>::new(),
        ino: 1,
        offset: 0,
        data: Box::new([]),
    };
    assert!(q
        .try_submit(
            fs::qos::IoClass::Critical,
            same_inode_job,
            Arc::clone(&same_inode_after),
        )
        .is_some());
    assert!(q.run_one());
    assert!(inode_barrier.is_complete());
    assert!(!unrelated_result.is_complete(), "barrier waited on an unrelated inode");
    assert!(!same_inode_after.is_complete(), "same-inode job crossed its barrier");
    assert!(q.run_one());
    assert!(same_inode_after.is_complete());
    assert!(!unrelated_result.is_complete());
    assert!(q.run_one());
    assert!(unrelated_result.is_complete());

    // Bound: a third job cannot be accepted by a capacity-2 queue until the
    // worker removes one; completion does not affect capacity accounting.
    let q = TxnQueue::with_capacity(2);
    let first = dummy_job(&q, fs::qos::IoClass::Normal);
    let second = dummy_job(&q, fs::qos::IoClass::Normal);
    let third_result = Arc::new(JobResult::new());
    let third = JobKind::WriteRange {
        storage: std::sync::Weak::<ext4::Ext4Storage>::new(),
        ino: 0,
        offset: 0,
        data: Box::new([]),
    };
    assert!(q
        .try_submit(fs::qos::IoClass::Normal, third, Arc::clone(&third_result))
        .is_none());
    assert_eq!(q.pending_len(), 2);
    assert!(q.run_one());
    assert!(first.is_complete() || second.is_complete());
    let third = JobKind::WriteRange {
        storage: std::sync::Weak::<ext4::Ext4Storage>::new(),
        ino: 0,
        offset: 0,
        data: Box::new([]),
    };
    assert!(q
        .try_submit(fs::qos::IoClass::Normal, third, Arc::clone(&third_result))
        .is_some());
    assert_eq!(q.pending_len(), 2);

    // Result wakeup happens once; duplicate completion must not overwrite the
    // first published value or wake a second time.
    struct CountWake(AtomicUsize);
    impl WakeCallback for CountWake {
        fn wake(&self, _events: PollEvents) {
            self.0.fetch_add(1, AtomicOrdering::SeqCst);
        }
    }
    let result = Arc::new(JobResult::new());
    let wake_counter = Arc::new(CountWake(AtomicUsize::new(0)));
    let token = result
        .waiters
        .register_oneshot(PollEvents::all(), Arc::clone(&wake_counter) as Arc<dyn WakeCallback>);
    assert!(!result.is_complete());
    assert!(result.complete(Ok(JobValue::Unit)));
    assert!(result.is_complete());
    assert!(matches!(result.value(), Some(Ok(JobValue::Unit))));
    assert_eq!(wake_counter.0.load(AtomicOrdering::SeqCst), 1);
    assert!(!result.complete(Err(Errno::EIO)));
    assert!(matches!(result.value(), Some(Ok(JobValue::Unit))));
    assert_eq!(result.completion_count(), 2);
    assert_eq!(wake_counter.0.load(AtomicOrdering::SeqCst), 1);
    drop(token);
    println!("Ext4 txn queue bounds, priority, barrier, wakeup and duplicate completion passed");
}

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if page_cache::policy_name() == "none" {
        let cache = page_cache::InodePageCache::new(1, 1, |_, bytes| {
            bytes.fill(42);
            Ok(())
        });
        assert!(cache.get_or_load_page(0, CacheAccess::read()).unwrap().is_none());
        assert_eq!(mm::live_frames(), 0);
        let page = cache.get_or_load_page(0, CacheAccess::Fault).unwrap().unwrap();
        let mut byte = [0];
        assert_eq!(page.read_bytes(0, &mut byte), 1);
        assert_eq!(byte, [42]);
        println!("Page-cache none policy bypasses buffered reads and loads fault pages");
        return;
    }
    let [image, path, reference] = args.as_slice() else {
        panic!("usage: ext4_probe IMAGE PATH EXPECTED_FILE");
    };
    check_txn_queue();
    DISK.set(HostFile::open(image).unwrap()).unwrap();
    let ext4 = ext4::Ext4Fs::new().expect("missing EXT4 superblock");
    let path = path.to_str().unwrap();
    let inode = disk_inode(&ext4, path);
    let actual = ext4.read_file(&inode);
    let expected = std::fs::read(reference).unwrap();

    assert_eq!(actual.len(), expected.len(), "{path}: length");
    let mismatch = actual.iter().zip(&expected).position(|(a, b)| a != b);
    assert_eq!(mismatch, None, "{path}: first mismatching byte");
    println!("{path}: inode {}, {} bytes match", inode.ino, actual.len());

    let file = open_ro(&ext4, inode.clone());
    if path == "/dense" {
        check_sequential_reads(&file, &expected);
        check_cache_sharing(&ext4, &file, &expected);
        check_cache_bound(&file);
    }
    if expected.len() >= ext4.block_size + 100 {
        check_read_ranges(&file, ext4.block_size, &expected);
    }
    if path == "/dense" {
        check_native(&ext4, &expected);
        check_io_coalescing(&ext4, &inode);
        if page_cache::policy_name() == "lru" {
            check_writable_roundtrip(image);
            check_fsync_full_range_persists(image);
            check_inline_inplace_flush_persists(image);
            check_inline_fallback_shapes(image);
            check_background_writeback_persists(image);
            check_redirty_during_writeback();
            check_failed_page_load();
            check_dirty_qos();
            check_qos_ablation();
        }
    }
    drop(file);
    drop(ext4);
    assert_eq!(mm::live_frames(), 0);
}
