# ReCraft 文档索引

| 文档 | 内容 |
|---|---|
| [DESIGN.md](DESIGN.md) | 总体设计（架构、存储、反编译阶梯、质量门禁、AI、里程碑） |
| [DEVELOPMENT.md](DEVELOPMENT.md) | 开发与构建：架构图、界面能力、CLI 示例、语料与打包 |
| [M0.md](M0.md) / [M0-REPORT.md](M0-REPORT.md) | 里程碑 M0 计划与验收报告 |
| [M1.md](M1.md) | 函数发现、字符串/xref、运行时符号、CLI/UI |
| [M2.md](M2.md) | 反编译 L1/L2、IR 语义、类型、MCP、已知限制 |
| [M3.md](M3.md) | 质量门禁、AI、性能、打包 |
| [M4.md](M4.md) | 公开预览状态与检查清单 |
| [QUALITY.md](QUALITY.md) | 指标定义、基线、golden 流程 |
| [SLEIGH.md](SLEIGH.md) | AArch64 的 Kuna SLEIGH 纯 Rust 解码后端、中立操作数扩展与更新流程 |
| [X86-KUNA-SPIKE.md](X86-KUNA-SPIKE.md) | x86-64 换 Kuna SLEIGH 的可行性试验：规格、影子对比、neutral 适配器、Kuna 反汇编/lifter/CFG 接入、性能与待补缺口（spike 分支） |
| [PERF.md](PERF.md) | 1 GiB 性能门禁方法与结果 |
| [UI.md](UI.md) | UI 设计基线（表面/文字/间距令牌、缩放、交互态、视图与窗口） |
| [MCP.md](MCP.md) | MCP 工具/资源协议 |
| [AI.md](AI.md) | 分析助手、只读工具、provider/prompt 安全、预算 |
| [DEMO.md](DEMO.md) | 10 分钟演示脚本（CLI + GUI + MCP + 本地 LLM） |
| [RELEASE.md](RELEASE.md) | 打包/发布/安装器检查清单 |
| [FAQ.md](FAQ.md) | 十问十答 |
| [ROADMAP.md](ROADMAP.md) | 里程碑状态与近期优先项 |
| [NEXT.md](NEXT.md) | 当前结构缺口（多入口循环）、实现地图与验收标准 |
| [CHANGELOG-0.1.0.md](CHANGELOG-0.1.0.md) | 0.1.0 开发明细存档（完整增量/修复/移除记录） |
| [cases/](cases/) | 真实样本案例（crackme Win64，含 SHA-256 与重建脚本） |
| [ICON.md](ICON.md) | 图标概念与规范 |
| REPORT-2026-*.md | 各阶段收尾报告（历史记录） |
| [REPORT-2026-12-27-kuna-decompiler.md](REPORT-2026-12-27-kuna-decompiler.md) | Kuna 反编译器接入可行性调研（上游现状、CLI/库对比、许可与推荐路线） |
| [REPORT-2026-12-28-kuna-library-spike.md](REPORT-2026-12-28-kuna-library-spike.md) | Kuna 反编译库接入与默认后端切换：实测、差距与回退路径 |
| [REPORT-2026-12-30-kuna-edit-writeback.md](REPORT-2026-12-30-kuna-edit-writeback.md) | Kuna 视图编辑写回研究：现状链路、实测缺口、绑定表与分阶段方案 |
| [adr/](adr/) | 架构决策记录 ADR-001…ADR-020（headless core、UI 框架、存储、许可、Kuna 默认后端等） |

仓库根目录另有：README、CHANGELOG、CONTRIBUTING、SECURITY、TRADEMARK、LICENSE、NOTICE。
