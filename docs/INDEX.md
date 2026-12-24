# TwinTail OS 文档索引

> 核对日期：2026-12-24。最终代码基线为 `main @ 680f65ecffc8efc2970c32d0022e46f6bd64dc6b`（Ext4 并发屏障严格验证）；最终材料以仓库根目录当前版本为准。

## 当前工程指南

| 文档 | 用途 |
|---|---|
| [构建与运行](BUILD.md) | 环境、工具链、RV64/LA64 构建、运行与常见参数 |
| [开发与测试](DEVELOPMENT.md) | 模块开发、调试与专项回归入口 |
| [参考文献](REFERENCES.md) | 规范、内核资料、工具与上游项目地址 |
| [官方评测对接](oscomp-evaluation.md) | 评测契约、镜像与官方盘基线口径 |

## 实验与验证证据

- [证据总入口](evidence/README.md)：实验报告、结果与原始日志的阅读方式。
- [G31 真实 SMP 报告](evidence/G31_QOS_SMP_REPORT.md)：最终性能、尾延迟、后台吞吐代价与持久性验证。
- [Ext4 并发屏障严格验证](evidence/EXT4_BARRIER_SMP_REPORT.md)：最终内核 RV64 9/9、LA64 3/3，含关机后磁盘与内容核对。
- [Network 双核认证](evidence/NET_SMP_CERTIFICATION.md)：RV64/LA64 Network ABI 的 SMP2 验证。
- [进程移植报告](evidence/PROCESS_PORT_REPORT.md) · [最终进程修复](evidence/PROCESS_EXEC_FINAL_FIX.md)：ProcessMemory、fork/exec/回收与最终修复。
- [Ext4 J0–J2](evidence/J0_J1_J2_REPORT.md) · [J3–J4](evidence/J3_J4_REPORT.md)：事务 worker、有序持久性、异步限流与批写。
- [项目总总结](evidence/PROJECT_SUMMARY.md)：从 rCore 教学内核到最终状态的研发历程与适用边界。
- [官方原盘历史记录](evidence/OFFICIAL_IMAGE_TEST_1203.md)：RV64 单核 24 组兼容性基线，仅作历史参考。
- `evidence/experiments/`：QoS、屏障、易失缓存强注入等实验脚本。
- `evidence/results/`：各轮 CSV/JSON/Markdown 汇总与解析结果。
- `evidence/raw/`：g1…g37 各阶段原始日志、构建输出与被评内核哈希。

## 送审与复核

- [送审核对报告](review/送审核对报告-20261224.md)：提交项核对、文档修订与复验记录。
- [线上仓库提交记录截图](review/线上仓库提交记录-20261224.png)：GitHub 公开 main 历史页面。
- `review/evidence-20261224/`：宿主测试、RV64/LA64 构建与最终代码复验日志。

## 历史研发资料的保留方式

早期逐阶段文档（如 `PROCESS_*_STAGE*.md`、阶段合并记录、旧设计手册与旧测试状态）已从当前文档树精简，不再作为最终工程入口。它们未被删除出历史，仍可通过 Git 找回，例如：

```bash
git log --all -- docs/PROCESS_FORK_STAGE3.md
git show <commit>:docs/PROCESS_FORK_STAGE3.md
```

精简后的过程叙事以根目录 [过程性资料.pdf](../过程性资料.pdf) 为准；性能、持久性与功能结论以本索引列出的最终证据报告和原始日志为准。
