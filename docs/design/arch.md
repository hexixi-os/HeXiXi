# `hx-mm-types` 与 `hx-arch`（双架构 HAL 收口）设计文档

## 1. 模块定位与边界

- **所属架构层级**：
  - `crates/hx-mm-types`：**Layer 0（纯契约与算法层）**，承载地址、页号、页表标志、页范围与三层（9+9+9）页表通用遍历算法，开启 `#![forbid(unsafe_code)]`，零硬件与 `#[cfg(target_arch)]` 依赖。
  - `crates/hx-arch`：**Layer 1（硬件与并发基座层）**，作为 Workspace 中唯一收口双架构（`riscv64` / `loongarch64`）条件编译、汇编入口、CSR/MMU/TLB/SMP/用户态原子拷贝与信号栈帧编解码的硬件抽象层（HAL）。
  - `os/src/arch/mod.rs`、`os/src/mm/address.rs`、`os/src/mm/user_access.rs`、`os/src/trap/mod.rs`、`os/src/syscall/signal/frame.rs`：**Layer 4 装配与薄封装层**，通过 Trait 与函数重导出消费 `hx-mm-types` / `hx-arch`，消除业务层的架构条件编译与内联汇编。
- **负责范围（In Scope）**：
  - `hx-mm-types`：`PhysAddr`、`VirtAddr`、`PhysPageNum`、`VirtPageNum`、`StepByOne`、`SimpleRange`、`VPNRange`、`PPNRange`、`PteFlags`/`PTEFlags`、`MapPerm`/`MapPermission`、`RawPte`、`PteCodec`、`PageTableMemory`、`GenericPageTable`。
  - `hx-arch`：
    - 统一双架构 HAL Trait 契约：`ArchCpu`、`TrapFrameOps`、`ArchMmu`、`ArchUserAccess`、`ArchSignalFrame`、`ArchIrqController`（PR-28 桩接口，PR-32 接入 PLIC/EIOINTC）。
    - 统一无条件编译的 `TrapCause`（含 `Breakpoint`、`FloatingPoint`、`TimerInterrupt`、预留 `ExternalInterrupt(u32)` 与 `SoftwareInterrupt`）。
    - RV64 / LA64 启动与异常汇编（`entry.S`、`smp_entry.S`、`trap.S`、`switch.S`）、启动信息探测（RV64 FDT / LA64 QEMU `fw_cfg`）、SBI/ACPI 关机与控制台原语、RV64 SMP 从核拉起与远程 TLB 失效。
    - 纯 Rust 可在宿主机单测的双架构位编解码器（`hx_arch::codec`：RV64 Sv39 / LA64 PTE 编解码与 Linux LP64 `rt_sigframe` `mcontext` 编解码）。
- **明确不负责范围（Out of Scope）**：
  - 物理帧分配器、内核堆、VMA/CoW、ELF 装载与页缓存策略（保留在 `os/src/mm/`）。
  - VirtIO MMIO 与 PCI 总线驱动统一（按路线图在 PR-30 完成，因此 `os/src/drivers/` 暂保留 MMIO/PCI 传输选择及 `os/src/main.rs` 处的板级常量选择）。
  - 外部中断控制器（PLIC / LoongArch EIOINTC+PCH-PIC）硬件驱动与 LoongArch64 SMP 多核（按路线图分别在 PR-32 与 PR-33 实现）。
- **允许依赖的 crate 白名单（对照 [ARCHITECTURE.md](../ARCHITECTURE.md) §2.2 DAG）**：
  - `hx-mm-types`：仅依赖 `bitflags`（零内部 crate 依赖，零 `unsafe`，零 `target_arch`）。
  - `hx-arch`：仅依赖 Layer 0 的 `hx-abi`、`hx-mm-types`，以及 `target_arch = "riscv64"` 下的 `riscv` CSR crate（严禁反向依赖 `os` 或 `hx-sync`）。

---

## 2. 核心数据结构与公开 Trait 契约

### 2.1 `hx-mm-types` 契约

| 类型 / Trait | 职责与不变式 |
|---|---|
| `PhysAddr` / `VirtAddr` / `PhysPageNum` / `VirtPageNum` | 4 KiB 页对齐与取整（`floor`/`ceil` 对 `0` 安全无下溢）、39 位规范虚址符号扩展（`From<VirtAddr> for usize`）、三层 9 位索引拆解 `VirtPageNum::indexes()`、`VirtAddr::new_raw` 保留 LA64 DMW 高位直映地址 |
| `SimpleRange<T>` / `VPNRange` / `PPNRange` | 左闭右开 `[start, end)` 页号区间迭代、包含与重叠判定 |
| `PteFlags` / `MapPerm` / `RawPte` / `PteCodec` | 架构无关软权限位与架构可插拔硬件 PTE 编解码器 |
| `PageTableMemory` + `GenericPageTable<C, M>` | 三层（9+9+9）页表映射、翻译、改权、重映射、空目录页回收与 OOM 分支回滚，全部纯安全 Rust 实现并支持宿主机内存 Mock 单测 |

### 2.2 `hx-arch` 契约与跨层依赖倒置

`hx-arch` 实现 [ARCHITECTURE.md](../ARCHITECTURE.md#33-hx-arch双架构-hal-契约rv64--la64) 定义的六大 Trait，并通过 `CurrentArch` 与 `TrapContext` 对上层暴露统一接口：

| Trait / 类型 | 核心能力 | RV64 实现要点 | LA64 实现要点 |
|---|---|---|---|
| `ArchCpu` | `cpu_id`、本地 IRQ 屏蔽/恢复、`wait_for_interrupt`、`send_ipi`、`boot_secondary_cpus`、`shutdown` / `shutdown_with_status` | `tp` 核号、`sstatus.SIE`、`wfi`、OpenSBI HSM/sPI、`VIRT_TEST` 退出 | 单核 `0`、`CRMD.IE`、`idle 0`、ACPI GED S5 关机 |
| `TrapFrameOps` | 统一 `pc`/`sp`/`ra`/`fp`/`tls`/`syscall_id`/`syscall_args`/`set_return_value`/`set_arg`/`set_kernel_sp`/`new_user` | 映射 `x[1/2/4/8/10..15/17]` + `kernel_hart` | 映射 `x[1/3/2/22/4..9/11]` + `f[32]/fcsr/fcc`（保留 `offset_of!` 编译期布局断言） |
| `ArchMmu` | `phys_to_virt`、`kernel_virt_to_phys`、`mmio_phys_to_virt`、`encode_pte`/`decode_pte`、`activate_table`、`flush_tlb_local`/`flush_tlb_all`、`fence_icache`、`trampoline_paddr`、`kernel_regions`、`FLUSH_TLB_ON_DROP` | 恒等直映、Sv39 PTE（SMP 预置 A/D 位）、`sfence.vma` + SBI RFENCE、`strampoline` 与 `.text/.rodata/.data/.bss/RAM/MMIO` 恒等表项 | DMW `0x9000_...` / `0x8000_...`、`kernel_virt_to_phys` 显式剥离 48 位以上 DMW 位、配对页 PTE、`invtlb`、`FLUSH_TLB_ON_DROP = true` |
| `ArchUserAccess` | `copy_from_user_raw`/`copy_to_user_raw`/`copy_live_bytes`/`zero_user_raw` 与 8/16/32/64 位标量原子读写 | SMP 下使用单条 `lbu/sb/lhu/sh/lwu/sw/lw/ld/sd` 内联汇编避免 Rust 内存模型 UB | 单核直接指针访问（PR-33 扩展为 LA64 SMP 原子访存） |
| `ArchSignalFrame` | `MINSIGSTKSZ`、`FRAME_SIZE`、`SIGRETURN_TRAMPOLINE`、`encode_mcontext`/`decode_mcontext` | 2048 B / 1088 B，保存 `sepc + x[1..32]` | 4096 B / 880 B，保存 `sepc + x[1..32] + FPU_CTX(f[0..32]/fcc/fcsr)` 并先校验魔数再回写 |
| `ArchIrqController` | `init_boot_cpu`/`init_secondary_cpu`/`enable_irq`/`disable_irq`/`claim_irq`/`complete_irq` | PR-28 桩实现（PR-32 接入 PLIC） | PR-28 桩实现（PR-32 接入 EIOINTC+PCH-PIC） |

**零反向依赖回调机制**：
- `install_kernel_trap(handler: usize)` 由 `os::trap` 传入 `trap_from_kernel` 入口地址；
- `return_to_user(cx, cx_va, token, before_return: fn())` 由 `os::trap` 传入 `sync::leave_kernel`，在不引入 `hx-arch -> hx-sync` 依赖的前提下保证 `kernel_hart` 与 `stvec` 写入仍严格早于释放内核锁；
- `boot_secondary_cpus(hart_mask, kernel_token, secondary_entry: fn(usize) -> !)` 由 `os::main` 注入从核入口 `secondary_cpu_main`，`hx-arch::riscv64::smp` 仅保存函数指针并在 `_start_secondary -> rust_secondary` 中跳转。

### 2.3 上层架构条件编译收口统计

本次 PR-28 将 `os/src/` 中的 `#[cfg(target_arch)]` 从 **17 个文件 77 处**收口至 **5 个文件 15 处**：
- **完全清零（0 处）**：`os/src/arch/`、`os/src/trap/`（`mod.rs`、`context.rs` 已移入 `hx-arch`）、`os/src/mm/`（`memory_set.rs`、`user_access.rs`、`mod.rs`、`address.rs`、`page_table.rs`）、`os/src/syscall/signal/frame.rs`、`os/src/fdt.rs`（已移入 `hx-arch`）、`os/src/config.rs`、`os/src/task/mod.rs`、`os/src/lang_items.rs`、`os/src/drivers/virtio_hal.rs`。
- **计划内保留（15 处）**：`os/src/main.rs` 的板级模块选择（2 处）与 `os/src/drivers/{mod,net,block/mod,block/secondary}.rs` 的 VirtIO MMIO/PCI 传输选择（13 处，留待 PR-30 统一 VirtIO 驱动栈时移除）。

---

## 3. 并发模型与锁序

- `hx-mm-types` 为纯值类型与单线程可组合算法层，无全局状态与内部锁。
- `hx-arch` 内部仅包含无锁原子全局变量：
  - `TIMER_FREQ: AtomicUsize`（启动/首次读取后只读，Relaxed 读写）；
  - `ONLINE` / `NEXT_HART` / `SECONDARY_ENTRY`（`riscv64::smp`，Acquire/Release 配对同步从核拉起，无自旋锁，不会与 Level 0~7 任何锁构成循环依赖）。
- **中断上下文安全性**：`ArchCpu::irq_disable` / `irq_restore`、`ArchMmu::flush_tlb_local`、`console_putchar` 与 `trap_info` 均为纯寄存器/MMIO 原子操作，不触发堆分配、不睡眠、不获取任何上层锁；`os/src/sync/mod.rs` 继续将 `hx_arch::hart_id` 与 `irq_*` 注入 `hx-sync::ArchHooks`，维持 Level 6/7 关中断锁语义。

---

## 4. 关键机制与边界条件

1. **LA64 直映窗口（DMW）与物理地址转换显式化**：
   - 旧代码依赖 `PhysAddr::from(virt)` 利用 LA64 `PA_BITS = 48` 隐式截断 `0x9000_0000_0000_0000` DMW 前缀。抽出 `hx-mm-types` 后，改由 `ArchMmu::kernel_virt_to_phys(va)` 显式剥离内核直映高位，同时 `ArchMmu::phys_to_virt` 通过 `VirtAddr::new_raw` 保留 64 位 DMW 地址，避免 39 位规范虚址掩码破坏高位映射。
2. **双工具链零告警兼容**：
   - RV64 与宿主机使用 `nightly-2022-08-05`（`rustc 1.64.0-nightly`），LA64 使用 `1.98.1` + `RUSTC_BOOTSTRAP=1`。`hx-arch` 将 `#[cfg_attr(target_arch = "riscv64", feature(panic_info_message))]`、`asm_const` 与 `write_panic_message` 收口在 crate 内部，使 `os/src/main.rs` 与 `os/src/lang_items.rs` 摆脱工具链差异条件编译，且宿主机/RV64 UP/RV64 SMP/LA64 四套目标均 0 告警。
3. **异常与 OOM 回滚**：
   - `GenericPageTable::map` 在分配缺失的二级与三级页表时先完成两级分配再发布目录项，OOM 时立即调用 `free_unpublished_table` 归还中间页表帧，避免向远端页表遍历器暴露半成品分支。
   - `la64_decode_mcontext` 先校验缓冲区长度与 `FPU_CTX_MAGIC` 头部再修改 `TrapContext`，非法信号帧返回 `Err(Errno::EINVAL)` 且不污染原寄存器上下文。

---

## 5. 验证与回归门禁

### 5.1 宿主机单元测试

```bash
cargo test -p hx-mm-types -p hx-arch -p hx-abi -p hx-sync -p easy-fs
python3 -m unittest discover -s tools/oscomp/tests -p "test_*.py" -v
```

- `hx-mm-types`（7 项）：`PhysAddr`/`VirtAddr` 规范符号扩展与边界取整（含 `0`）、`VPN::indexes()`、`VPNRange` 重叠与空区间、`MapPerm -> PteFlags`、`GenericPageTable` 映射/翻译/改权/重映射/空目录回收及 OOM 分支回滚。
- `hx-arch`（4 项）：`BootInfo::parse_bootargs`、RV64 Sv39 PTE（含 SMP A/D 位）与目录往返、LA64 PTE 与目录往返、RV64/LA64 信号 `mcontext` 编解码与坏魔数拒绝。

### 5.2 内核零告警构建门禁

```bash
make all
make all SMP=1 KERNEL_OUT=/tmp/kernel-rv-smp
make kernel-la
```

三套构建均保持 **0 条告警**，且根目录产物 `./kernel-rv` 与 `./kernel-la` 契约不变。

### 5.3 QEMU 双架构与 SMP 专项及官方原盘回归门禁

```bash
# 专项回归（fork CoW / mmap VMA / LoongArch64 启动 / RV64 SMP）
KERNEL=kernel-rv bash tools/oscomp/test_fork_cow.sh /tmp/pr28-fork-cow.log
KERNEL=kernel-rv bash tools/oscomp/test_mmap_vma.sh /tmp/pr28-mmap-vma.log
KERNEL=kernel-la bash tools/oscomp/test_loongarch_boot.sh /tmp/pr28-la-boot.log
KERNEL=/tmp/kernel-rv-smp bash tools/oscomp/test_smp.sh /tmp/pr28-smp.log

# 官方 2025 初赛原盘（RV64 UP / LA64 UP / RV64 SMP 连续 5 次 basic + busybox）
python3 tools/oscomp/run_official_matrix.py <sdcard-rv.img> /tmp/pr28-rv-up basic \
  --suite <suite> --judges <judges> --kernel kernel-rv --smp 1 --legacy-image --strict
python3 tools/oscomp/run_official_matrix.py --arch loongarch64 <sdcard-la.img> /tmp/pr28-la-up basic \
  --suite <suite> --judges <judges> --kernel kernel-la --smp 1 --legacy-image --strict
for i in 1 2 3 4 5; do
  python3 tools/oscomp/run_official_matrix.py <sdcard-rv.img> "/tmp/pr28-rv-smp-$i" basic \
    --suite <suite> --judges <judges> --kernel /tmp/kernel-rv-smp --smp 2 --legacy-image --strict
done
```
