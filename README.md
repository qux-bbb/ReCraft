# ReCraft

<img src="assets/recraft.png" width="96" align="right" alt="ReCraft 应用图标：字母 R 与一条青色扫描线">

**简体中文** | [English](README.en.md)

ReCraft 是一个 二进制逆向工具：反汇编与反编译 PE32/PE32+、ELF32/ELF64 与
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

[`docs/README.md`](docs/README.md) 索引了全部设计与里程碑文档；建议从
[`docs/DESIGN.md`](docs/DESIGN.md) 开始，然后阅读 [`docs/FAQ.md`](docs/FAQ.md) 和
[`docs/ROADMAP.md`](docs/ROADMAP.md)。图标概念与规范见
[`docs/ICON.md`](docs/ICON.md)。


## 架构

无界面核心 + 命令总线 + MCP 服务器 + 原生 UI 客户端。完整设计见
[`docs/DESIGN.md`](docs/DESIGN.md)。

```mermaid
flowchart TB
    subgraph storage
        fmt[recraft-format<br/>PE32/PE32+] --> st[recraft-storage<br/>SQLite + journal]
        dec[recraft-decode<br/>iced-x86] --> ir[recraft-ir<br/>LIR lift]
    end
    st --> core[recraft-core<br/>Session / Command bus / undo]
    ir --> core
    core --> ana[recraft-analysis<br/>CFG / xrefs / strings / symbols]
    core --> dc[recraft-decompile<br/>L1 structure / L2 types]
    ana --> dc
    dc --> app[recraft-app]
    core --> app
    core --> q[recraft-query<br/>shared read tools]
    dc --> q
    app --> cli[recraft-cli]
    app --> ui[recraft-ui<br/>gpui-kit]
    app --> mcp[recraft-mcp<br/>stdio JSON-RPC]
    app --> ai[recraft-ai<br/>explain / proposals / providers]
    q --> mcp
    q --> ai
    ai --> cli
    ai --> ui
```

所有写入（重命名/注释/原型/apply_type）都经过 `recraft-core` 的日志命令总线；
分析结果存放在派生表中，可以随时重建。图中的 `recraft-app` 是规划中的编排层（当前仍是
空壳），CLI/UI 目前直接使用 `recraft-core`、`recraft-analysis`、`recraft-decompile` 等
下层 crate 的 API。

## 构建

需要 Rust **1.90+**（stable，gpui-kit 的下限）。Windows 上不需要其他工具链。

```powershell
cargo build --workspace
cargo test --workspace
```

针对项目运行桌面应用（也可以把 PE 文件拖到窗口上）：

```powershell
cargo run -p recraft-ui -- path\to\sample.rcraft
```

构建产物是 `target\debug\recraft.exe`（图形界面）与 `target\debug\recraft-cli.exe`
（命令行，cargo 包名仍为 `recraft-ui` / `recraft-cli`）。

### 界面（gpui-kit）

图形界面只有一条线：[gpui-kit](https://gpui-kit.com/)（pin 在 `=0.11.0`）。egui 版已退役，
迁移过程记录在 [ADR-016](docs/adr/ADR-016-gpui-kit-migration.md)、
[ADR-017](docs/adr/ADR-017-gpui-parity-checklist.md)、
[ADR-018](docs/adr/ADR-018-gpui-presentation-parity.md)，
收尾决定见 [ADR-019](docs/adr/ADR-019-retire-egui.md)。

界面能力：反汇编（虚拟化变高行、逐 token 着色、拖选/`Ctrl+C`、`Shift+滚轮`横移）、伪代码、
函数/字符串/名称/段/导入/导出/输出面板、交叉引用窗口（`X` / `Ctrl+J`）、`G`/`N`/`;` 快速输入、
`Ctrl+P` 命令面板、图形视图（分层布局、滚轮平移、`Ctrl+滚轮`缩放）、十六进制、AI 侧栏与 MCP
面板；支持拖放打开工程/二进制、「选项 → 重新分析」（无工程时禁用；右键状态栏左下角的分析指示器
同样可以重新分析或取消分析）、字符串编辑/隐藏/标为字符串、Tab 在反汇编
与伪代码之间切换、`Ctrl+=`/`Ctrl+-`/`Ctrl+0` 整窗缩放。窗口尺寸、缩放、语言、主题、dock 布局
与每个工程上次查看的函数记忆在 `%LOCALAPPDATA%\ReCraft\gpui-state.json`；重开工程时，函数窗口、
反汇编和反编译同步回到上次查看的函数。

先在命令行导入二进制（`strings`、`funcs`、`decompile`、`search`、`callgraph` 等只读命令
也接受 PE 路径，并自动分析到临时项目）：

```powershell
cargo run -p recraft-cli -- analyze C:\Windows\System32\notepad.exe --out notepad.rcraft
cargo run -p recraft-cli -- import C:\Windows\System32\notepad.exe -o notepad.rcraft
cargo run -p recraft-cli -- disasm notepad.rcraft --count 40
cargo run -p recraft-cli -- decompile notepad.rcraft --addr entry
cargo run -p recraft-cli -- decompile notepad.rcraft --addr entry --structured
cargo run -p recraft-cli -- decompile notepad.rcraft --addr entry --l2
cargo run -p recraft-cli -- analyze notepad.rcraft
cargo run -p recraft-cli -- strings notepad.rcraft
cargo run -p recraft-cli -- xrefs notepad.rcraft --addr entry
cargo run -p recraft-cli -- imports notepad.rcraft
cargo run -p recraft-cli -- search notepad.rcraft --bytes "4d5a" --limit 5
cargo run -p recraft-cli -- search notepad.rcraft --string "This program"
cargo run -p recraft-cli -- callgraph notepad.rcraft --json
cargo run -p recraft-cli -- batch notepad.rcraft --script batch.json --dry-run
cargo run -p recraft-cli -- eval C:\Windows\System32\kernel32.dll
cargo run -p recraft-cli -- metrics notepad.rcraft --list
cargo run -p recraft-cli -- lint notepad.rcraft --level l1
cargo run -p recraft-cli -- golden notepad.rcraft --dir golden-out --check
cargo run -p recraft-cli -- export-pseudo notepad.rcraft --dir pseudo-out --only-unstructured
```

分析语料使用 MSVC（无 CRT）构建，同时作为回归基准，其中导出表 + `.pdata` 是基准真值：

```powershell
.\corpus\build.ps1
cargo run -p recraft-cli -- eval .\corpus\build\x64\corpus.exe
# 链接器 map：每个函数的基准真值，包括未导出的辅助函数。
cargo run -p recraft-cli -- eval .\corpus\build\x64\corpus.exe --map .\corpus\build\x64\corpus.map
```

Go 样本用于验证运行时符号恢复（保留 `pclntab`）：

```powershell
.\corpus\build-go.ps1
cargo run -p recraft-cli -- import .\corpus\build\go\corpus-go.exe -o go.rcraft
cargo run -p recraft-cli -- analyze go.rcraft
cargo run -p recraft-cli -- funcs go.rcraft    # main.main, runtime.*, ...
```

C++ 样本用于验证符号 demangle：

```powershell
.\corpus\build-cpp.ps1
cargo run -p recraft-cli -- import .\corpus\build\cpp\corpus-cpp.dll -o cpp.rcraft
cargo run -p recraft-cli -- analyze cpp.rcraft
cargo run -p recraft-cli -- funcs cpp.rcraft   # recraft::DemoTarget::get(void) const, ...
cargo run -p recraft-cli -- demangle "?overloaded@recraft@@YAHH@Z"
```

Rust 样本用于验证只有 Rust 二进制才有的形制（panic/unwind、vtable 动态派发、闭包环境、
`format!` 背后的 `core::fmt` 单态化、同一泛型的两个实例）与 legacy 名称 demangle：

```powershell
.\corpus\build-rust.ps1
cargo run -p recraft-cli -- import .\corpus\build\rust\corpus-rust.dll -o rust.rcraft
cargo run -p recraft-cli -- analyze rust.rcraft
cargo run -p recraft-cli -- funcs rust.rcraft   # rust_add_leaf, rust_entry, rust_shapes, ...
```

Windows 构建是 `cdylib`（PE 只能从导出表取名）；`bash corpus/build-linux.sh` 会另出
`libcorpus-rust.so`，它保留 `.symtab`，所以 `corpus_rust::…` 这类 legacy 名称会走
`rustc_demangle`（哈希后缀被去掉），由测试 `the_rust_elf_corpus_demangles_legacy_names` 守着。

真实样本（CTF crackme）的源码镜像与重建脚本在 `corpus\real\crackme\`：只提交 `src\crackme.c`，
`build.ps1` 用 MSVC 重建出与 `docs\cases\crackme_win_x64.md` 相同 SHA-256 的镜像，`build-linux.sh`
把同一份源码编成 Linux ELF（gcc `-O2` 的动态 PIE，保留 `.symtab`），用来覆盖 ELF 反编译路径。
二进制、map 与 `.rcraft` 都是构建产物，不入库。

对应的门禁是 `cargo test -p recraft-decompile --lib real_crackme`：PE 版跑前 160 个函数的
lint（L1+L2）与 160 份 golden，ELF 版跑全量 lint、结构化率与覆盖率下限，本地存在
`tests/golden/crackme-elf/` 时再做快照对比。两个版本都**只在构建产物存在时执行**，干净检出
（以及 Windows CI）会静默跳过；加 `-- --nocapture` 能看到 `skipping: … not found` 与
需要运行的构建命令。

### 打包

```powershell
# release build + green zip + SHA256SUMS（不含安装包）
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package.ps1 -NoInstaller
#   → dist/recraft-v0.4.0-windows-x64.zip, dist/ReCraft-0.4.0/, dist/SHA256SUMS.txt

# 检测到 Inno Setup 6.3+ 时同时生成 setup.exe
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package.ps1
#   → dist/recraft-v0.4.0-windows-x64-setup.exe
#     (Inno Setup 6, 按机器装到 %ProgramFiles%\ReCraft, 一次 UAC)

# 安装包：静态结构 + 载荷 + 安装/卸载（需提权提示符）
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/verify-setup.ps1
```

安装包用 Inno Setup 6.3+ 构建：把 `ISCC.exe` 放进 PATH、设置 `INNO_SETUP_HOME`，或正常安装
（`winget install JRSoftware.InnoSetup` / https://jrsoftware.org/isdl.php）都能被自动找到。
没有 Inno Setup 的机器用 `-NoInstaller` 只出 zip，CI 用 `-RequireInstaller` 强制要求。
发布清单见 [`docs/RELEASE.md`](docs/RELEASE.md)；CI 会上传 zip（package job）、setup.exe
（installer job）和校验和作为构建产物。

安装（下载哪个包、校验、向导选项、卸载）见上面的
[安装（从 Release 下载）](#安装从-release-下载) 一节。


## 贡献

欢迎贡献。贡献按 **AGPL-3.0-only** 入库（inbound = outbound）：提交时用 `git commit -s`
签署 [DCO](https://developercertificate.org/) 即可，没有 CLA，也没有版权转让——你写的东西
仍然属于你，只是以 AGPL 授权给所有人。

见 [`CONTRIBUTING.md`](CONTRIBUTING.md)。

绝不要提交恶意样本或二进制文件——只使用本地、未提交的测试数据。

## 许可

- **AGPL-3.0-only**（见 [`LICENSE`](LICENSE)）：分发二进制或通过网络提供服务时，必须提供
  对应源码。本项目不另售商业许可。
- “ReCraft”名称和 logo 受 [`TRADEMARK.md`](TRADEMARK.md) 约束。
