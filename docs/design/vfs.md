# `hx-driver-core` 与 `hx-vfs-core`（多扇区设备与五层 VFS 基座）设计文档

## 1. 模块定位与边界

- **所属架构层级**：
  - `crates/hx-driver-core`：**Layer 0（纯契约与算法层）**，定义多扇区 `BlockDevice`、`NetDevice`、`CharDevice` 与 `IrqHandler` 统一设备接口，开启 `#![forbid(unsafe_code)]`，解除主内核对 `easy_fs::BlockDevice` 的直接耦合。
  - `crates/hx-vfs-core`：**Layer 0（纯契约与算法层）**，定义经典五层 VFS（`FileSystemType` / `FileSystem` / `Dentry` / `Inode` / `OpenFile`）、动态文件系统注册表 `FileSystemRegistry`、路径解析器（`resolve_path` / `resolve_parent`）及统一 `PageCacheView` / `CachedPage` 契约，开启 `#![forbid(unsafe_code)]`。
  - `os/src/drivers/` 与 `os/src/fs/`（`file.rs`、`devfs.rs`、`path.rs`、`mount.rs`、`page_cache.rs`、`vfs/*.rs`）：**Layer 2/4 适配与装配层**，将 VirtIO 块/网驱动与现有 `ext4`、`overlay`/`tmpfs`、`procfs`、`devfs`、`persistent`（EasyFS）接入新基座，消除 `enum MountBackend` 与 `File` Trait 对 `net`/`syscall` 的反向耦合。
- **负责范围（In Scope）**：
  - `hx-driver-core`：`SECTOR_SIZE`、`PAGE_BLOCK_SIZE`、`validate_block_range`、`BlockDevice`（支持 4 KiB 多扇区 `read_blocks`/`write_blocks`/`read_page`/`write_page` 与 `flush`）、`NetDevice`、`CharDevice`、`IrqHandler`。
  - `hx-vfs-core`：`MountFlags`、`FileType`、`InodeMeta`、`MetaPatch`、`DirEntry`、`CacheAccess`、`PageCacheStats`、`CachedPageBacking`、`HeapPageBacking`、`CachedPage`、`PageCacheView`、`FileSystemType`、`FileSystem`、`FileSystemRegistry`、`Dentry`（正/负 `dcache` 与挂载点穿越）、`Inode`、`OpenFile`（`as_any()` + `pollable()`）、`resolve_path` / `resolve_parent`。
  - `os/src/drivers/`：`BLOCK_DEVICE` 切换为 `Arc<dyn hx_driver_core::BlockDevice>`，RV64 `VirtIOBlock`、LA64 `VirtIOBlock`、`SecondaryDisk` 实现多扇区 `BlockDevice`，仅在 `EasyFsBlockAdapter` 保留极薄 `easy_fs::BlockDevice` 适配；`VirtioNetDevice` 实现 `hx_driver_core::NetDevice` 供 `os/src/net/device.rs` 消费。
  - `os/src/fs/`：删除 `File` 上的 `socket()`/`unix_socket()`/`epoll()`/`pipe()`/`timerfd()`/`signalfd()` 反向方法，改由 `File::as_any()` 与 `hx_sync::Pollable` 接入；用动态 `FS_REGISTRY` + `KernelFs` 取代 `enum MountBackend`；通过 `FramePageBacking` 与 `InodePageCache` 将 `os/src/fs/page_cache.rs` 接入 `PageCacheView`；将 2,270 行的 `os/src/fs/mod.rs` 切分为 `mod.rs`（503 行）、`file.rs`、`devfs.rs`、`path.rs`、`mount.rs` 与 `vfs/{mod,ext4_inode,proc_dev,mem_mount,persistent_vfs,root_overlay,generic}.rs`。
- **明确不负责范围（Out of Scope）**：
  - RV64 与 LA64 VirtIO 传输层统一升级到同一版 `virtio-drivers` 与可写 EXT4 + 脏页回写（按路线图在 PR-30 基于本基座即插即用落地）。
  - 进程资源锁解耦与移除残留 `UPSafeCell` / 全局大内核锁（BKL）（按路线图在 PR-31 分层推进）。
  - PLIC / EIOINTC 外部中断驱动与 `epoll` 全回调唤醒循环替换（按路线图在 PR-32 接入）。
- **允许依赖的 crate 白名单（对照 [ARCHITECTURE.md](../ARCHITECTURE.md) §2.2 DAG）**：
  - `hx-driver-core`：仅依赖 `hx-abi`（零 `unsafe`，零 `target_arch`，零 `easy-fs`）。
  - `hx-vfs-core`：仅依赖 `hx-abi`、`hx-mm-types`、`hx-driver-core`、`hx-sync`、`bitflags`（零 `hx-arch`、零 `os`、零 `unsafe`，100% 宿主机 `cargo test` 可测）。

---

## 2. 核心数据结构与公开 Trait 契约

### 2.1 `hx-driver-core` 设备契约

| Trait / 辅助函数 | 核心方法 | 语义与不变式 |
|---|---|---|
| `validate_block_range` | `(start_block, buf_len, block_size, num_blocks) -> SysResult<u64>` | 统一校验对齐（非整块/零长返回 `EINVAL`）与越界/溢出（返回 `EIO`） |
| `BlockDevice` | `block_size`、`num_blocks`、`is_read_only`、`read_blocks`、`write_blocks`、`flush`、`read_page`、`write_page` | 原生支持 4 KiB 多扇区批量 I/O；只读盘拒绝写入返回 `EROFS`；`flush` 显式下刷设备写缓存 |
| `NetDevice` | `mac_address`、`can_receive`、`can_transmit`、`receive`、`transmit`、`irq_number` | 解耦 `os::net::EthernetDevice` 与具体 VirtIO 网卡结构，空队列返回 `EAGAIN`、过小缓冲返回 `EINVAL` |
| `CharDevice` | `read_char`、`write_char`、`ioctl`、`irq_number` | 面向 UART/RTC/RNG 等字符设备的统一读写与控制抽象 |
| `IrqHandler` | `handle_irq(irq: u32)` | 预留给 PR-32 外部中断控制器的中断分发回调 |

### 2.2 `hx-vfs-core` 五层 VFS 与 `PageCacheView` 契约

```mermaid
flowchart LR
    REG["FileSystemRegistry<br/>(RwSpinLock)"] -->|mount| FS["FileSystem<br/>(SuperBlock)"]
    FS -->|root_dentry| D["Dentry (dcache)<br/>children / mounted_fs / mount_parent"]
    D -->|inode| I["Inode<br/>lookup / create / rename / read_at"]
    I -->|page_cache| PC["PageCacheView<br/>CachedPage (4 KiB)"]
    I -->|open| OF["OpenFile<br/>as_any() + pollable()"]
    OF -->|pollable| P["hx_sync::Pollable"]
```

- **动态挂载注册（`FileSystemRegistry`）**：`mount(2)` 通过 `FS_REGISTRY.mount(fstype, source, dev, flags)` 查找已注册的 `FileSystemType`（含别名如 `ramfs -> tmpfs`、`devfs -> devtmpfs`、`msdos -> vfat`），彻底移除封闭 `enum MountBackend`。后续 PR-30 可写 EXT4 只需调用 `mount::register_filesystem(Arc::new(WritableExt4Type))` 即可通过 `GenericVfsFs` 与 `VfsOpenFile` 无缝接入。
- **目录项缓存与挂载穿越（`Dentry` + `resolve_path`）**：
  - `Dentry` 保存正/负缓存（`inode: IrqSpinLock<Option<Arc<dyn Inode>>>`）、子节点表（`children: RwSpinLock<BTreeMap<String, Arc<Dentry>>>`）、挂载栈（`mounted_fs`）与反向挂载父指针（`mount_parent`）。
  - `effective_dentry()` 自动沿挂载栈进入子文件系统根；`logical_parent()` 使 `..` 与 `full_path()` 正确跨出挂载点返回父文件系统。
  - `resolve_path` / `resolve_parent` 严格执行 `.`、`..`、末尾 `/` 强制目录检查、最多 40 层符号链接展开（超限 `ELOOP`）、`NAME_MAX = 255` 与 `PATH_MAX = 4096` 校验。
- **零反向耦合的 `OpenFile` / `File` 契约**：
  - `File` 移除 `socket()`/`unix_socket()`/`epoll()`/`pipe()`/`timerfd()`/`signalfd()` 六个反向方法，统一暴露 `as_any(&self) -> &dyn Any` 与 `pollable(&self) -> Option<&dyn Pollable>`。
  - `Pipe`、`NamedFifoFile`、`SocketFile`、`UnixSocket`、`EventFdFile`、`TimerFdFile`、`SignalFdFile` 全部实现 `hx_sync::Pollable`；`epoll_ctl` 直接以 `target.pollable().is_some()` 判定可监听性，并通过 `as_any().downcast_ref::<Epoll>()` 拒绝自嵌套与完成事件收集。
  - `procfs` 的 `/proc/<pid>/fd/<n>` 以标准 POSIX `S_IFSOCK`（`mode & 0o170000 == 0o140000`）识别套接字，彻底解除 `os/src/fs/` 对 `crate::net` 的反向依赖。
- **统一页缓存视图（`PageCacheView`）**：
  - `os/src/fs/page_cache.rs` 保留全部 `lru` / `adaptive` / `none` 替换策略与 `/proc/page_cache` 观测字段，新增 `FramePageBacking`（封装 `Arc<FrameTracker>` 并暴露 `PhysPageNum` 供零拷贝 `mmap`）与 `InodePageCache`（实现 `get_or_load_page`、`mark_dirty`、`flush_range`、`truncate_from`、`stats`），并挂接至 `Ext4VfsInode::page_cache()`。

---

## 3. 并发模型与锁序

严格遵循 [ARCHITECTURE.md](../ARCHITECTURE.md) §4 全局 8 级锁序，本次 PR-29 新增结构全部采用 `hx-sync` 原语，**零新增 `UPSafeCell`**：

| 组件 | 锁类型 | 所属锁级别 | 交互与并发红线说明 |
|---|---|---|---|
| `FS_REGISTRY` / `MOUNTS` | `RwSpinLock` | **Level 0** | `mount_fs`/`umount_fs` 在锁外执行路径检查、块设备探测、`FS_REGISTRY.mount` 与 `fs.sync()`/`fs.unmount()`，绝不持自旋锁睡眠或重入 `MOUNTS` |
| `Dentry::children` / `mounted_fs` | `RwSpinLock` | **Level 1** | `lookup_child`/`create_child`/`rename_child` 均在锁外调用 `Inode` I/O 方法；跨目录 `rename_child` 严格按 `Arc::as_ptr(&old_dir) < Arc::as_ptr(&new_dir)` 升序加锁（红线 3） |
| `Dentry::inode` | `IrqSpinLock` | **Level 1** | 仅保护单个 `Option<Arc<dyn Inode>>` 指针读写，临界区为 O(1) |
| `InodePageCache::dirty_pages` | `IrqSpinLock` | **Level 3** | `flush_range` 先快照脏页号并释放锁，再在锁外逐页调用 flusher 写盘，避免持 Level 3 锁触发 Level 5 块设备 I/O |
| `ProcSnapshot::offset` / `MemFs::mount_prefix` | `IrqSpinLock` | **Level 4** | `ProcSnapshot::read` 在锁外拷贝 `UserBuffer`（红线 2） |
| `VirtIOBlock` / `SecondaryDisk` / `VirtioNetDevice` | `IrqSpinLock` | **Level 5** | 串行化 VirtIO 描述符环与 MMIO/PCI 寄存器访问；允许内部调用 Level 7 堆/帧分配器 |

---

## 4. 关键机制与边界条件

1. **多扇区 4 KiB DMA 与内核栈安全**：
   - `os/src/fs/ext4.rs::read_at` 对 512 B 对齐且长度 `>= 512 B` 的区间自动合并为单次最高 4 KiB（8 扇区）的 `BLOCK_DEVICE.read_blocks` 调用，同时精确累加 `SECTORS_READ` 以保持 `/proc/page_cache` 观测口径一致。
   - LA64 `VirtIOBlock`（`virtio_pci.rs`）与 `SecondaryDisk`（`secondary.rs`）使用 `VirtioHal::share` 提供的连续堆 DMA bounce buffer，因此直接转发多扇区 `read_blocks`/`write_blocks` 而不分配栈上 4 KiB 对齐缓冲，避免耗尽任务内核栈。
   - RV64 `VirtIOBlock`（旧版 `virtio-drivers` 过渡实现，PR-30 统一）仅在单个 512 B 切片跨物理页边界时使用 512 B 栈上对齐缓冲，页内切片零拷贝直通。
2. **动态注册表与无枚举多态桥接**：
   - 内置驱动（`ProcVfs`、`DevVfs`、`MemMountFs`、`PersistentVfs`、`RootOverlayFs`）在 `FileSystemType::mount` 中返回零 `unsafe` 的 `MountedKernelFs(Arc<dyn KernelFs>)` 包装，挂载表通过 `into_kernel_fs` 识别内置实现；任意未包装的外部 `hx_vfs_core::FileSystem` 自动落入 `GenericVfsFs` 适配器，实现零侵入热插拔。
3. **异常回滚与兼容边界**：
   - `EasyFsBlockAdapter` 将 `easy_fs::BlockDevice` 依赖严格隔离在 `os/src/drivers/block/mod.rs`（仅服务于传统 `easy-fs` 根盘与辅助持久化盘）。
   - `VfsOpenFile` 遵循红线 2：在调用底层 `OpenFile::read/write` 前后于锁外完成 `UserBuffer` ↔ 内核缓冲区拷贝。
   - `MemFs` 将 `mount_prefix` 升级为 `Arc<IrqSpinLock<String>>`，使 `FileSystemType::mount` 与 `bind_mount_target` 分离后所有已打开目录的 `full_path()` 仍与挂载点实时一致。
4. **已知限制：`dcache` 无容量上限**：
   - `Dentry::children` 为无上限的 `BTreeMap<String, Arc<Dentry>>`。父节点以**强引用**持有子节点，因此子目录被 `unlink` 后，其自身条目会正常释放，但其下整棵子树仍被该子目录的 `children` 持有而**无法及时回收**（`Drop` 不触发）。`invalidate_children()` 只清空 `children`，不递归释放子树。
   - 对比：`Ext4Inode` 侧的 `lookup_cache`（512 上限）与 `directory_cache` 均有上限，唯独 VFS 层 `dcache` 没有。
   - **实测影响（2026-12-09，官方 2025 原盘）**：`ltp-musl`（1394 用例）结束后 `dcache` 存活 6,930 个 `Dentry`，约 1.2 MB，占内核堆（509 MB）**0.24%**；`busybox-musl` 为 3,256 个 / 0.12%；`basic-musl` 为 77 个。`entries` 随 `unlink`/`rename` 正常震荡回落，仅 `nodes` 单调增长。
   - **当前结论**：oscomp 评测为「跑完 24 组即关机」的有限生命周期，量级在 1 MB 内，**暂不修复**。若后续面向长期运行场景，需将 `children` 改为 `Weak<Dentry>` + LRU 淘汰，并同步改造 `logical_parent()` / `full_path()` 的父链遍历；该改动涉及 `rename_child` 的 `Arc::as_ptr` 升序锁序红线，须作为独立 PR 并跑满 24 组矩阵回归。

---

## 5. 验证与回归门禁

### 5.1 宿主机单元测试

```bash
cargo test -p hx-driver-core -p hx-vfs-core -p hx-abi -p hx-sync -p hx-mm-types -p hx-arch -p easy-fs
python3 -m unittest discover -s tools/oscomp/tests -p "test_*.py" -v
```

- `hx-driver-core`（3 项）：4 KiB 多扇区读写与 `flush`、未对齐/越界/只读盘错误码（`EINVAL`/`EIO`/`EROFS`）、`NetDevice`/`CharDevice`/`IrqHandler` Trait 契约。
- `hx-vfs-core`（5 项）：`FileSystemRegistry` 动态注册/别名/嵌套挂载与挂载点穿越、`..` 跨出挂载点与卸载恢复、路径解析/相对与绝对符号链接/链式跳转/40 层 `ELOOP`、同目录与跨目录 `rename`/`ENOTEMPTY`/`EISDIR`/子树环 `EINVAL`/跨挂载 `EXDEV`、硬链接 `nlink` 与负 `dcache` 刷新、`PageCacheView` 脏页刷回/截断与 `OpenFile::as_any()` + `Pollable` 解耦验证。

### 5.2 内核零告警构建门禁

```bash
make all
make all SMP=1 KERNEL_OUT=/tmp/pr29-kernel-rv-smp
make kernel-la
```

三套配置（`rustc 1.64.0-nightly` + LA64 `1.98.1 --locked`）均须 **0 条告警** 通过，根目录产物 `./kernel-rv` 与 `./kernel-la` 契约不变。

### 5.3 QEMU 双架构、SMP 与存储/网络专项回归门禁

```bash
# VFS / OverlayFS / PageCache / 持久化 EasyFS / 网络 VirtIO / Pipe / SMP 专项回归
bash tools/oscomp/test_vfs_abi.sh riscv64 /tmp/pr29-vfs-rv.log
bash tools/oscomp/test_vfs_abi.sh loongarch64 /tmp/pr29-vfs-la.log
QEMU_SMP=2 bash tools/oscomp/test_vfs_abi.sh riscv64 /tmp/pr29-vfs-smp.log
bash tools/oscomp/test_overlay_fs.sh /tmp/pr29-overlay.log
bash tools/oscomp/test_page_cache_policy.sh reuse /tmp/pr29-page-cache.log
bash tools/oscomp/test_persistent_fs.sh all /tmp/pr29-persist
bash tools/oscomp/test_net_abi.sh --virtio all /tmp/pr29-net
bash tools/oscomp/test_net_abi.sh --virtio --smp 2 riscv64 /tmp/pr29-net-smp.log
bash tools/oscomp/test_pipe_wait.sh riscv64 /tmp/pr29-pipe-rv.log
bash tools/oscomp/test_pipe_wait.sh loongarch64 /tmp/pr29-pipe-la.log
bash tools/oscomp/test_smp.sh /tmp/pr29-smp.log

# 官方 2025 初赛原盘（RV64 UP / LA64 UP / RV64 SMP 连续 5 次 basic + busybox）
python3 tools/oscomp/run_official_matrix.py <sdcard-rv.img> /tmp/pr29-rv-up basic busybox \
  --suite <suite> --judges <judges> --kernel kernel-rv --smp 1 --legacy-image --strict
python3 tools/oscomp/run_official_matrix.py --arch loongarch64 <sdcard-la.img> /tmp/pr29-la-up basic busybox \
  --suite <suite> --judges <judges> --kernel kernel-la --smp 1 --legacy-image --strict
for i in 1 2 3 4 5; do
  python3 tools/oscomp/run_official_matrix.py <sdcard-rv.img> "/tmp/pr29-rv-smp-$i" basic \
    --suite <suite> --judges <judges> --kernel /tmp/pr29-kernel-rv-smp --smp 2 --legacy-image --strict
done
```
