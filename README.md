# ReCraft

<img src="assets/recraft.png" width="96" align="right" alt="ReCraft 应用图标：字母 R 与一条青色扫描线">

**简体中文** | [English](README.en.md)

> **状态：0.3.0（技术预览）已发布** —— 0.2.0 之后的列表/图形/数据区按 IDA 重做、行构建下沉
> core（CLI/MCP 与 GUI 同一份列表）、局部变量位置注释与安装包右键动词一次收口，发布包见
> [Releases](https://github.com/qux-bbb/ReCraft/releases)。
> 支持导入/分析 PE32/PE32+（x64 + Win32）、ELF32/ELF64（i386 + x86-64）与
> **ARM64（ELF/PE，AArch64）**；带签名、ABI 和类型的结构化伪 C（“带签名”指函数签名，不是代码签名）；通过带撤销的
> 日志命令总线执行重命名/注释/原型/结构体类型/栈变量命名/字符串编辑；MCP 服务器（默认只读，
> `--write` 开写工具）；AI 辅助（只读分析助手：GUI 侧栏与 `ai ask` 同一实现，可附带选中内容
> 追问），内置 CRT 签名 43 条，系统提示词中英文可改。
> 质量门禁：语料语义覆盖率 **97.4%**、结构化率 **100%**；真实样本 notepad 覆盖率
> **99.6%**、结构化 **97.6%**（494/506）；crackme **92.9%**（460/495）、Go
> **91.9%**（2,998/3,261）；1 GiB 样本：导入约 4 秒，
> 分析约 0.3 秒，峰值 5.6 MiB（debug）。发布包未签名（SmartScreen 会提示“未知发布者”），
> 请用 `SHA256SUMS.txt` 校验；预览清单见 [`docs/M4.md`](docs/M4.md)，
> 常见问题见 [`docs/FAQ.md`](docs/FAQ.md)。

ReCraft 是一个 AI 原生的二进制逆向工程平台：反汇编与反编译 PE32/PE32+、ELF32/ELF64 与
ARM64（AArch64），从第一天就内置 MCP 服务器和 LLM 辅助。

它是独立的净室实现，**与 Hex-Rays / IDA Pro 没有关联**，不使用 IDA 的 SDK、数据库格式或
签名库。

## 为什么选择 ReCraft

- **原生，不是 Electron**：Rust + egui 桌面应用；没有 webview，也没有 Python 运行时。
- **反编译器完全公开**：LIR → SSA-lite → 结构化伪 C；每个 token 都能映射回指令地址；
  每一处改动都有黄金快照守护。
- **AI 只读，绝不静默写入**：助手只有只读工具，给出的改名/注释只是正文建议；写库与手工
  修改走同一条日志命令总线（可撤销）。
- **AI 需先配置 provider**：只有配好端点/模型/密钥才会向模型发请求，发送前脱敏并受
  token 预算限制；每次提问都重新走一遍，不做结果缓存。
- **MCP 原生**：OpenCode 等 agent 可以通过 MCP 服务器查询函数、伪代码、
  交叉引用、字符串、导入和调用图；`--write` 还能直接重命名、写注释和原型（每步可 undo）。
- **诚实的工程**：记录已知限制，量化质量门禁，使用可复现语料（MSVC、无 CRT，
  链接器 map 作为基准）。

| | ReCraft | IDA Pro | Ghidra |
|---|---|---|---|
| 价格 / 许可 | AGPL-3.0-only | 商业 | Apache-2.0 |
| 界面 | 原生 Rust/egui | 原生 | Java/Swing |
| 反编译器 | 自研（可读，不保证可编译） | Hex-Rays（成熟） | 成熟 |
| MCP / AI 辅助 | 内置 | 插件/附加组件 | 插件 |
| 1 GiB 样本门禁 | ✅ 自动化 | ✅ | ✅ |
| IDA 插件生态 | ❌ | ✅ | ❌ |

## 安装（从 Release 下载）

发布页提供两个包（Windows x64，未签名预览版）和一个校验文件：**安装版 setup.exe**（推荐）与
**便携 zip**。（0.3.0 及更早的 Release 附件仍是 MSI；本节的 setup.exe 从下一次打包/发布起
提供，构建方式见下文“打包”。）

1. **打开 [Releases](https://github.com/qux-bbb/ReCraft/releases/latest)**，进最新一版
   （当前 `v0.3.0`）的 Assets 列表。
2. **按用途下载**（GUI 与命令行 `recraft-cli.exe` 两个包都含，没有单独的 exe 附件）：
   - `recraft-v0.3.0-windows-x64-setup.exe`（约 14.9 MiB）——Inno Setup 安装程序，装到
     `%ProgramFiles%\ReCraft`；一个安装包同时带简体中文与英文向导，安装时可选择目录、
     PATH/桌面快捷方式/右键菜单；
   - `recraft-v0.3.0-windows-x64.zip`（约 17.9 MiB）——解压即用，不写注册表、不需要管理员；
   - `SHA256SUMS.txt`——上面两个包的 SHA-256，运行前先校验。
3. **校验下载**：
   ```powershell
   Get-FileHash .\recraft-v0.3.0-windows-x64-setup.exe -Algorithm SHA256
   # 与 SHA256SUMS.txt 里对应行比较；不一致就不要运行
   ```
4. **安装**（二选一）：
   - **setup.exe**：双击 → SmartScreen 提示时 **更多信息 → 仍要运行** → 同意一次 UAC →
     **选择语言**（默认跟随系统，可切 English）→ 欢迎页 → **选择安装位置**（默认
     `%ProgramFiles%\ReCraft`）→ **附加任务**（PATH/桌面快捷方式/右键菜单，默认全勾）→
     安装 → 完成页可勾选立即启动。
   - **zip**：解压到任意目录（例如 `D:\Tools\ReCraft`），运行其中的 `recraft.exe`；命令行用
     同目录的 `recraft-cli.exe`，想随处调用就自己把该目录加进 PATH。
5. **验证安装**：装完后开始菜单出现 **ReCraft** 文件夹（含 **ReCraft** 与 **ReCraft 命令行**），
   终端里确认版本：
   ```powershell
   recraft-cli --version   # 勾了 PATH 才能在任意终端直接用，否则用完整路径
   ```
   zip 版直接运行解压目录里的 `recraft.exe`；两种装法都可以把 PE/ELF 样本拖进窗口打开
   （右键菜单只有安装版会加）。
6. **卸载**：设置 → 应用 → 已安装的应用 → ReCraft → 卸载（静默：
   `"%ProgramFiles%\ReCraft\unins000.exe" /VERYSILENT`；zip 版直接删目录）。卸载会删除安装
   目录、开始菜单/桌面快捷方式、PATH 条目和 HKLM 注册项，但**不会删除**
   `%LOCALAPPDATA%\ReCraft`（`layout.json` 里的布局/主题和 `recent.txt` 最近项目）；要彻底
   清理，卸载后手动删除该目录即可。

> **从旧版 MSI 升级**：0.3.0 及更早发布的是 WiX MSI。装本安装包前先在“已安装的应用”里卸载
> 旧 MSI，两者使用不同的卸载登记，setup 不会自动接管旧 MSI；先卸再装可避免两套登记和文件归属
> 混在一起。

向导的**附加任务**页有三个复选框，都可以不选：

- **将 recraft-cli 加入系统 PATH**（默认勾选）：装完可以在任意终端直接运行 `recraft-cli`；
  不想改系统 PATH 就取消勾选。静默安装用 `/TASKS="addtopath,desktopicon,contextmenu"` 选择
  需要的任务，`/TASKS=""` 全不选，`/MERGETASKS="!addtopath"` 只关掉 PATH。
- **创建桌面快捷方式**（默认勾选）：在桌面建一个 ReCraft 图标；不想建就取消勾选。开始菜单
  快捷方式始终会建。
- **在文件右键菜单中添加“用 ReCraft 打开”**（默认勾选）：在资源管理器里右键任意文件多出
  **用 ReCraft 打开**，直接打开 PE/ELF 样本或 `.rcraft` 工程；不想加就取消勾选。Windows 11
  的经典菜单项在 **显示更多选项**（Shift+F10）里。

不勾 PATH 也能用：开始菜单的 **ReCraft 命令行**打开即位于安装目录；`recraft-cli.exe` 和 GUI
一样注册了 App Paths，`Win+R` 输入 `recraft-cli` 也能启动。安装包还会把 ReCraft 登记到
“设置 → 默认应用”的列表里（Capabilities/RegisteredApplications），`.rcraft` 的最终默认项仍由
用户和系统选择决定。

预览二进制**没有代码签名**（刻意决定：2026-11-14 起签名不在计划内，见
[`docs/RELEASE.md`](docs/RELEASE.md)），所以 SmartScreen 会提示“未知发布者”，按第 4 步
绕过；完整性凭据就是 `SHA256SUMS.txt`。

安装包是**多语言**的：启动时先选语言（简体中文 / English），默认跟随系统 UI 语言，两种语言
共用同一个 `setup.exe`；静默安装用 `/LANG=chinesesimplified` 或 `/LANG=english`。向导文案与
语言文件在 `packaging/inno/`（中文翻译见 `packaging/inno/languages/ChineseSimplified.isl`），
打包不再需要按语言重打。

## 文档

[`docs/README.md`](docs/README.md) 索引了全部设计与里程碑文档；建议从
[`docs/DESIGN.md`](docs/DESIGN.md) 开始，然后阅读 [`docs/FAQ.md`](docs/FAQ.md) 和
[`docs/ROADMAP.md`](docs/ROADMAP.md)。图标概念与规范见
[`docs/ICON.md`](docs/ICON.md)。

## 目标（v1）

- **PE x64 + Win32 x86 + ELF32/ELF64（i386 / x86-64）** 静态分析。ARM64 / 固件稍后支持。
- **自研反编译器**（LIR → SSA → 结构化类 C 伪代码）。输出可读，不保证可编译——
  每个 token 都能映射回指令地址。
- **可扩展到 1 GB 样本**并保持交互流畅（分页存储、后台分析）。
- **恶意样本初筛优先**：字符串、导入、交叉引用、API 行为标记、“查找 `main`”、
  “跟踪网络回调”。
- **MCP 原生 AI**：一个只读的**分析助手**（GUI 侧栏与 `recraft-cli ai ask` 同一套实现），
  模型自己调 13 个查询工具取证后作答；它只读，不写库，改名/注释仍走手工或 MCP 写工具。
- **原生 egui 界面**，紧凑的 IDA 风格布局，现代观感，默认简体中文（可切英文）
  （Fluent `.ftl` 资源位于 `crates/recraft-ui/locales/`）。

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
    app --> ui[recraft-ui<br/>egui/Glow]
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

需要 Rust **1.85+**（stable）。Windows 上不需要其他工具链。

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

### gpui-kit 预览版（实验，ADR-016）

界面正在从 egui 迁到 [gpui-kit](https://gpui-kit.com/)，两条线并存：`recraft.exe` 仍是 egui
产品版，迁移进度见 [`docs/adr/ADR-016-gpui-kit-migration.md`](docs/adr/ADR-016-gpui-kit-migration.md)。
预览版单独一个 workspace，不进入产品 workspace 的构建与 CI：

```powershell
cargo build --manifest-path crates/recraft-ui-gpui/Cargo.toml
.\crates\recraft-ui-gpui\target\debug\recraft-gpui.exe path\to\sample.rcraft
```

预览版已具备：反汇编（虚拟化变高行、逐 token 着色、拖选/`Ctrl+C`、`Shift+滚轮`横移）、伪代码、
函数/字符串/名称/段/导入/导出/输出面板、交叉引用窗口（`X` / `Ctrl+J`）、`G`/`N`/`;` 快速输入、
`Ctrl+P` 命令面板、图形视图（分层布局、滚轮平移、`Ctrl+滚轮`缩放）、十六进制、AI 侧栏与 MCP 面板；
还支持拖放打开工程/二进制、「选项 → 重新分析」、字符串编辑/隐藏/标为字符串、Tab 在反汇编与伪代码
之间切换、`Ctrl+=`/`Ctrl+-`/`Ctrl+0` 整窗缩放。窗口尺寸、缩放、语言与 dock 布局都记忆在
`%LOCALAPPDATA%\ReCraft\gpui-state.json`。功能面对齐见
[ADR-017](docs/adr/ADR-017-gpui-parity-checklist.md)，表现层收尾见
[ADR-018](docs/adr/ADR-018-gpui-presentation-parity.md)；默认 exe 仍是 egui 版，切换需另行确认。

打包预览版（与产品安装器完全分开：独立 AppId、安装目录与注册表根，可与 `ReCraft` 并存）：

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package-gpui.ps1
#   → dist/recraft-gpui-v0.3.0-windows-x64.zip
#   → dist/recraft-gpui-v0.3.0-windows-x64-setup.exe
#   → dist/SHA256SUMS-gpui.txt
```

预览版安装包同样用 Inno Setup：启动时选简体中文/English，可选安装目录，可选的桌面快捷方式
与 `.rcraft` 右键菜单。预览版只有 GUI、没有 `recraft-cli`，所以没有 PATH 选项；它只把自己
登记为 `.rcraft` 的“打开方式”（OpenWithProgids / 默认应用能力），不抢产品版已经占用的默认
关联。Inno Setup 6.3+ 的查找方式与产品安装包相同；`-NoInstaller` 只出 zip，CI 用
`-RequireInstaller`，完整安装/卸载检查用 `scripts/verify-gpui-setup.ps1`。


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
#   → dist/recraft-v0.3.0-windows-x64.zip, dist/ReCraft-0.3.0/, dist/SHA256SUMS.txt

# 检测到 Inno Setup 6.3+ 时同时生成 setup.exe
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package.ps1
#   → dist/recraft-v0.3.0-windows-x64-setup.exe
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

### 演示

```powershell
# 9-step CLI walkthrough, then open the GUI
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/demo.ps1 -Keep
```

完整的 10 分钟脚本（CLI + GUI + MCP 客户端 + 本地 LLM）见
[`docs/DEMO.md`](docs/DEMO.md)。

UI 二进制使用 OpenGL（Glow）渲染；wgpu/DX12 在 spike 阶段于 Intel UHD 驱动上崩溃，
见 [`docs/adr/ADR-002-ui-framework.md`](docs/adr/ADR-002-ui-framework.md)。

### MCP 服务器

通过 stdio 或 HTTP（有状态 MCP 会话）提供 Model Context Protocol 工具（默认只读，
`--write` 再开写工具）：`list_functions`、`get_disassembly`、`get_pseudocode`（L0/L1/L2）、
`xrefs_to/from`、`list_strings`、`list_imports`、`list_exports`、`get_metadata`、`callgraph`、
`search_bytes`、`function_summary`、`find_api_callers`，以及项目资源；`--write`
提供 `rename`/`set_comment`/`set_prototype`/`apply_type`/`define_function`/
`define_struct`/`batch`/`undo`（写工具支持 `expected_previous` 乐观并发检查）。
服务器不绑定单个项目：`open_program` 现场导入 PE/ELF（数据库默认落在
`%LOCALAPPDATA%\ReCraft\projects`）、`list_instances`/`use_instance` 在多个已打开样本间
切换、`save_project` 把项目文件另存一份。一次配置即可打开任意程序：

```powershell
cargo run -p recraft-cli -- serve-mcp                  # 空注册表，由 open_program 打开（推荐）
cargo run -p recraft-cli -- serve-mcp --write          # 另加写工具
cargo run -p recraft-cli -- serve-mcp notepad.rcraft   # 可选：预开一个项目
# newline-delimited JSON-RPC 2.0 on stdin/stdout; see docs/MCP.md
```

### AI 辅助

只有一个功能：**分析助手**——模型自己调用只读工具（函数、伪代码、xref、字符串、API 调用者）
取证后作答。GUI 侧栏和 CLI 是同一套实现、同一组工具与预算：

```powershell
cargo run -p recraft-cli -- ai ask notepad.rcraft "哪些函数在操作注册表？"
cargo run -p recraft-cli -- ai ask notepad.rcraft "谁解析命令行？" --json
cargo run -p recraft-cli -- ai provider        # 解析后的 provider 配置（不含密钥）
```

先在侧栏 ⚙（或环境变量）配置 provider：endpoint / model / API-key，存到
`%LOCALAPPDATA%\ReCraft\ai-settings.json`。助手只读，不改库；改名/注释仍走手工或 MCP 写工具。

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
