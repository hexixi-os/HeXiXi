# 构建与运行

支持 Ubuntu 22.04+（原生或 WSL2，不支持原生 Windows；WSL 请将仓库放在 Linux 文件系统内如 `~/HeXiXi`，避免 `/mnt/d/...`）。

## 1. 环境安装

### 实测工具链版本

| 组件 | 版本 | 说明 |
|---|---|---|
| Rust（RISC-V64 内核与用户态） | `nightly-2022-08-05` | 由 `rust-toolchain.toml` 自动锁定 |
| Rust（LoongArch64） | `1.98.1` | 目标 `loongarch64-unknown-none-softfloat` |
| Rust（宿主工具） | `stable` | 构建 `easy-fs-fuse` 与 `cargo-binutils 0.3.3` |
| QEMU | 8.2.2 / 10.2.1 / 11.1.3 | 使用自带 OpenSBI（`-bios default`） |
| 交叉编译器 / 工具 | `gcc-riscv64-linux-gnu`、`musl.cc` GCC 11.2.1、CMake 3.31.6 | 本地模拟盘用 `tools/oscomp/setup.sh` 自动准备 |

### 系统包与 Rust

```bash
sudo apt update
sudo apt install -y build-essential curl git make tmux \
  qemu-system-riscv gcc-riscv64-linux-gnu gcc-riscv64-unknown-elf \
  gdb-multiarch binutils-riscv64-unknown-elf
sudo ln -sf /usr/bin/gdb-multiarch /usr/local/bin/riscv64-unknown-elf-gdb

curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source "$HOME/.cargo/env"
cargo +stable install cargo-binutils --version 0.3.3 --locked
```

> 较旧的 Ubuntu（如 24.04）中 QEMU 包名为 `qemu-system-misc`。

### 国内 Cargo 镜像源（可选）

仓库同时使用锁定的 Cargo 1.64 nightly（`make all`）与 Cargo 1.98.1（`make kernel-la`）。
Cargo 1.64 用 sparse 源时需要 `[unstable] sparse-registry = true`，但 Cargo 1.98.1 会把该键报为
`unused config key`；只删该键又会让 1.64 无法使用 sparse 源。为同时兼容两者，可使用两个版本都支持的
Git 索引镜像（下面为 2026-12-24 在 RV64 与 LA64 构建中实测的配置）：

```toml
[source.crates-io]
replace-with = 'tuna-git'

[source.tuna-git]
registry = "https://mirrors.tuna.tsinghua.edu.cn/git/crates.io-index.git"

[net]
git-fetch-with-cli = true
```

> 若只使用 Cargo 1.64，可继续用 USTC sparse 源并保留 `[unstable] sparse-registry = true`；
> 若只使用 Cargo 1.98.1+，用 USTC sparse 源时应删除这个废弃键。

仓库提交了根 Workspace、`user/`、`easy-fs-fuse/` 的 `Cargo.lock`。修改依赖时请同步更新对应的 lockfile。

## 2. 构建内核

### RISC-V64（单核 / 双核）

```bash
make all                         # 评测内核 kernel-rv（单核，内嵌 oscomp_runner）
make all SMP=1                   # 双核评测内核（依赖 OpenSBI HSM/RFENCE）
make -C os build                 # 开发构建：os.bin + easy-fs 镜像 fs.img
make -C os clean
```

可选构建参数：
- `SMP=1`（开启双架构多核支持）
- `LOCKDEP=1`（开启基于 8 级锁序的运行时 Debug Lockdep 检查）
- `PAGE_CACHE_POLICY=lru|adaptive|none`（默认 `lru`）
- `PAGE_CACHE_FIXED_256=1`（固定 256 页页缓存基线，用于对照实验）
- `ELF_STARTUP_STATS=1`（开启 ELF/fork 启动统计）
- `KERNEL_OUT=<path>`（指定输出路径）

### LoongArch64（单核 / 多核）

```bash
rustup toolchain install 1.98.1 --profile minimal
rustup target add --toolchain 1.98.1 loongarch64-unknown-none-softfloat
make kernel-la                   # 单核评测内核（ELF 格式 kernel-la）
make kernel-la SMP=1             # 多核评测内核（IOCSR Mailbox/IPI + EIOINTC）
```

### 评测镜像与调试符号

Release profile 默认启用 `lto = "thin"` 与 `codegen-units = 1`；评测构建用 `cargo rustc` 在链接时对内嵌 `oscomp_runner` 开启 `-C opt-level=s` 并去掉 `oscomp_runner` 和 `kernel-la` 的符号与调试信息。`kernel-rv` 仍是裸二进制，带符号的 RV64 内核保存在 `target/riscv64gc-unknown-none-elf/release/os`。

普通 `cargo build --release` 保留调试信息。调试 LA64 时，先执行 `make kernel-la` 准备 runner，再用相同的内核特性构建带符号的 ELF。以下命令对应单核默认配置，多核时给 `--features` 补上 `smp`。

```bash
(cd os && RUSTC_BOOTSTRAP=1 cargo +1.98.1 build --locked --release \
  --target loongarch64-unknown-none-softfloat --features oscomp_runner)
```

调试时加载 `target/loongarch64-unknown-none-softfloat/release/os`。再次执行 `make kernel-la` 会重新生成去符号的版本。

## 3. 运行 easy-fs `usertests`

教学程序与评测 runner 从 ELF 初始栈读取参数。升级内核时请重新构建教学程序和 easy-fs 镜像。内核直启的 `initproc` 使用教学启动栈，经 `execve` 启动的程序会收到 ELF 加载器使用的 auxv 条目。

本分支在 `fs.img` 包含 `oscomp_runner` 时会优先启动 runner，导致 `make -C os run TEST=1` 直接退出。可用独立 easy-fs 镜像将 `usertests` 作为 `initproc` 启动：

```bash
work=$(mktemp -d)
mkdir -p "$work/names" "$work/root"
(cd user && cargo build --release --bins)
user_bins=user/target/riscv64gc-unknown-none-elf/release
for app in $(sed -n 's/^    ("\([a-z_0-9]*\)\\0".*/\1/p' user/src/bin/usertests.rs | sort -u); do
    touch "$work/names/$app"
    cp "$user_bins/$app" "$work/root/$app"
done
touch "$work/names/initproc"
cp "$user_bins/usertests" "$work/root/initproc"
(cd easy-fs-fuse && cargo +stable run --release -- -s "$work/names/" -t "$work/root/")
make all KERNEL_OUT="$work/kernel-rv"
qemu-system-riscv64 -machine virt -m 256M -nographic -bios default \
  -kernel "$work/kernel-rv" -snapshot -no-reboot \
  -drive "file=$work/root/fs.img,if=none,format=raw,id=x0" \
  -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0
```

## 4. EasyFS 持久化数据盘

评测根盘沿用只读 EXT4 和内存 Overlay。下面的 `easy-fs-fuse` 命令会在临时目录准备一块空 EasyFS 数据盘。

```bash
data_dir=$(mktemp -d)
mkdir -p "$data_dir/empty"
(cd easy-fs-fuse && cargo +stable run --locked --release -- -s "$data_dir/empty/" -t "$data_dir/")
```

在原有 QEMU 启动参数中加入第二块盘，并在后续启动时复用同一个 `fs.img`。如果原命令用全局 `-snapshot` 保护评测盘，改为在根盘的 `-drive` 参数中设置 `readonly=on`，让数据盘写入落到镜像文件。

```bash
# RISC-V64，使用根盘 virtio-mmio-bus.0 之外的空闲槽位
-drive "file=$data_dir/fs.img,if=none,format=raw,id=x1" \
-device virtio-blk-device,drive=x1,bus=virtio-mmio-bus.1

# LoongArch64，在根盘之后添加第二个现代 VirtIO PCI 块设备
-drive "file=$data_dir/fs.img,if=none,format=raw,id=x1" \
-device virtio-blk-pci,drive=x1,disable-legacy=on,romfile=
```

在客机中，用 `mkdir` 创建挂载目录，用 `mount` 接入数据盘。

```sh
mkdir -p /persist
mount -t easyfs /dev/vdb /persist
```

EasyFS 支持普通文件和目录、`rename` / `unlink`、`fsync` / `fdatasync` / `syncfs`、`MAP_SHARED` 映射的 `msync(MS_SYNC)`，也可执行盘上的 ELF。持久化依靠显式同步。单个路径分量最多 27 字节，单文件最多 8,468,480 字节。EasyFS 无日志和自动回写，数据盘后端暂不支持可写 EXT4 镜像。

在仓库根目录运行双架构回归，可以验证写入、重启后读取，以及空白盘和只读盘的挂载行为。

```bash
bash tools/oscomp/test_persistent_fs.sh all /tmp/hexixi-persistent-fs
```

## 5. 常见问题

| 现象 | 原因与处理 |
|---|---|
| `Updating crates.io index` 卡住 / 报 `-Z sparse-registry` | 按上文配置 TUNA Git 索引镜像，兼容 Cargo 1.64 与 1.98.1；不要同时保留 `[unstable] sparse-registry = true`（1.98.1 会报废弃键） |
| `make env` 安装 `cargo-binutils` 失败 | 先用 `cargo +stable install cargo-binutils --version 0.3.3 --locked` |
| 依赖提示需要新版 rustc | 使用已提交的 `Cargo.lock`；若重建，需 `cargo update -p regex --precise 1.7.3` |
| `make -C os run` 直接退出 | `fs.img` 含 `oscomp_runner` 被优先启动，见第 3 节 |
