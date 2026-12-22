# ReCraft

<img src="assets/recraft.png" width="96" align="right" alt="ReCraft 应用图标：字母 R 与一条青色扫描线">

**简体中文** | [English](README.en.md)

ReCraft 是一个二进制逆向工具：反汇编与反编译 PE32/PE32+、ELF32/ELF64 与
ARM64（AArch64），内置 MCP 服务器和 AI 助手。


## 截图

界面截图来自当前 GPUI 版本，示例工程为仓库中的 crackme 样本。

| 反汇编 | 反编译 |
| --- | --- |
| [![反汇编视图](docs/images/readme/zh/disassembly.png)](docs/images/readme/zh/disassembly.png) | [![反编译视图](docs/images/readme/zh/decompile.png)](docs/images/readme/zh/decompile.png) |

| 图形概览 | 字符串 |
| --- | --- |
| [![图形概览](docs/images/readme/zh/graph.png)](docs/images/readme/zh/graph.png) | [![字符串视图](docs/images/readme/zh/strings.png)](docs/images/readme/zh/strings.png) |


## 安装（从 Release 下载）

发布页提供两个包（Windows x64，未签名预览版）和一个校验文件：**安装版 setup.exe**（推荐）与
**便携 zip**。（0.3.0 及更早的 Release 附件是 MSI；装本节的 setup.exe 前先卸载旧 MSI。）

**打开 [Releases](https://github.com/qux-bbb/ReCraft/releases/latest)**，进最新一版的 Assets 列表。

**按用途下载**（GUI 与命令行 `recraft-cli.exe` 两个包都含，没有单独的 exe 附件）：
   - `recraft-v*-windows-x64-setup.exe`——Inno Setup 安装程序，装到
     `%ProgramFiles%\ReCraft`；安装时可选择目录
   - `recraft-v*-windows-x64.zip`——解压即用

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
