# 参考链接

## 赛事与评测

| 名称 | 地址 | 说明 |
|---|---|---|
| 大赛平台 | http://course.educg.net | 评测提交平台 |
| 官方测试套件（GitHub） | https://github.com/oscomp/testsuits-for-oskernel | `pre-20250615`（原盘对应） / `2025_multiarch` |
| 官方测试套件（Gitee 镜像） | https://gitee.com/oscomp/testsuits-for-oskernel | GitHub 克隆不稳定时使用 |
| 公开判分与测例说明 | https://github.com/oscomp/oskernel-testsuits-cooperation | 各组说明与公开判分器 |
| 2025 初赛官方原盘 | https://github.com/oscomp/testsuits-for-oskernel/releases/tag/pre-20250615 | `sdcard-rv.img.xz` / `sdcard-la.img.xz` |

## 内核与规范

| 名称 | 地址 | 说明 |
|---|---|---|
| rCore-Tutorial-v3 | https://github.com/rcore-os/rCore-Tutorial-v3 | 上游教学内核 |
| rCore-Tutorial 教程 | https://rcore-os.cn/rCore-Tutorial-Book-v3/ | 内核结构参考 |
| RISC-V 指令集手册 | https://github.com/riscv/riscv-isa-manual | 特权架构与 Sv39 页表 |
| RISC-V SBI 规范 | https://github.com/riscv-non-isa/riscv-sbi-doc | OpenSBI / HSM / RFENCE 接口 |
| LoongArch64 架构文档 | https://loongson.github.io/LoongArch-Documentation/ | DMW 映射、TLB 重填与 EIOINTC/IPI 规范 |
| Linux 系统调用手册 | https://man7.org/linux/man-pages/man2/syscalls.2.html | 系统调用语义 |
| Linux 系统调用号表 | https://filippo.io/linux-syscall-table/ | 按架构查阅系统调用号 |

## 工具与镜像

| 名称 | 地址 | 说明 |
|---|---|---|
| rustup | https://rustup.rs | Rust 工具链管理 |
| cargo-binutils | https://github.com/rust-embedded/cargo-binutils | 提供 `rust-objcopy`（0.3.3） |
| musl 交叉编译器 | https://musl.cc | `riscv64-linux-musl-cross` |
| TUNA crates.io Git 索引镜像 | https://mirrors.tuna.tsinghua.edu.cn/git/crates.io-index.git | 国内 Git 索引；Cargo 1.64 与 1.98.1 实测均可用 |
| 本仓库 | https://github.com/hexixi-os/HeXiXi | 项目地址 |
