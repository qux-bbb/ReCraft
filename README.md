# ReCraft

<img src="assets/recraft.png" width="96" align="right" alt="ReCraft 应用图标：字母 R 与一条青色扫描线">

**简体中文** | [English](README.en.md)

ReCraft 是一个二进制逆向工具：支持 PE32/PE32+ 和 ELF32/ELF64，覆盖 x86、x64 与
ARM64（AArch64），内置 MCP 服务器和 AI 助手。


## 为什么做 ReCraft

起点是使用 IDA Pro 时的几个痛点：**太贵、约束多**，**配置 MCP 不方便**，**没有中文界面**。
所以 ReCraft 选择了：

- **开源、免费**：AGPL-3.0-only，源码可审计、可自己修改；
- **MCP 开箱即用**：内置 MCP 服务器，GUI 和命令行都能直接接入 AI 客户端；
- **中文优先**：默认简体中文界面，可切换 English；
- **自研反编译器**：不集成 IDA、Ghidra、RetDec 等外部反编译器。


## 截图

界面截图来自当前 GPUI 版本，示例工程为仓库中的 crackme 样本。

| 反汇编 | 反编译 |
| --- | --- |
| [![反汇编视图](docs/images/readme/zh/disassembly.png)](docs/images/readme/zh/disassembly.png) | [![反编译视图](docs/images/readme/zh/decompile.png)](docs/images/readme/zh/decompile.png) |

| 图形概览 | 字符串 |
| --- | --- |
| [![图形概览](docs/images/readme/zh/graph.png)](docs/images/readme/zh/graph.png) | [![字符串视图](docs/images/readme/zh/strings.png)](docs/images/readme/zh/strings.png) |


## 安装（从 Release 下载）

打开 [Releases](https://github.com/qux-bbb/ReCraft/releases/latest)，在最新一版的 **Assets** 中下载
Windows x64 包：

- `recraft-v*-windows-x64-setup.exe`（推荐）——安装版，装到
  `%ProgramFiles%\ReCraft`。
- `recraft-v*-windows-x64.zip`——便携版，解压即用。

两个包都包含 GUI 和命令行 `recraft-cli.exe`。预览版未签名，SmartScreen 可能提示“未知发布者”；
0.3.0 及更早的 MSI 请先卸载。

## 文档

- [设计与架构](docs/DESIGN.md)
- [开发与构建](docs/DEVELOPMENT.md)——源码构建、界面能力、CLI 示例、语料与打包
- [MCP 服务器](docs/MCP.md) · [AI 助手](docs/AI.md)
- [质量与性能](docs/QUALITY.md) · [FAQ](docs/FAQ.md) · [路线图](docs/ROADMAP.md)
- [全部文档](docs/README.md)


## 贡献

欢迎贡献。贡献按 **AGPL-3.0-only** 入库（inbound = outbound）：提交时用 `git commit -s`
签署 [DCO](https://developercertificate.org/) 即可，没有 CLA，也没有版权转让。详见
[`CONTRIBUTING.md`](CONTRIBUTING.md)。

绝不要提交恶意样本或二进制文件——只使用本地、未提交的测试数据。

## 许可

- **AGPL-3.0-only**（见 [`LICENSE`](LICENSE)）：分发二进制或通过网络提供服务时，必须提供
  对应源码。本项目不另售商业许可。
- “ReCraft”名称和 logo 受 [`TRADEMARK.md`](TRADEMARK.md) 约束。
