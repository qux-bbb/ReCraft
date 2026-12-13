# 打包与发布（DESIGN §13）

## 产物

`scripts/package.ps1` 生成：

| 文件 | 说明 |
|---|---|
| `dist/ReCraft-<version>/` | 绿色目录：`recraft.exe`（GUI）、`recraft-cli.exe`（命令行）、`LICENSE`、`NOTICE.md`、`README.md`、`CHANGELOG.md`、`VERSION.txt`、`docs/`（含 `adr/`、`cases/`） |
| `dist/recraft-v<version>-windows-x64.zip` | 便携 zip（约 17.9 MiB；含 rustls/ureq TLS 与整棵 docs） |
| `dist/recraft-v<version>-windows-x64-setup.exe` | Inno Setup 6 安装器（仓库要求 ISCC.exe 6.3+；CI installer job 必建） |
| `dist/SHA256SUMS.txt` | zip、两个 exe 与 setup.exe（若生成）的 SHA-256 |

```powershell
# release build + zip +（检测到 Inno Setup 时）setup.exe
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package.ps1
# 复用 target\release
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package.ps1 -NoBuild
# 仅 zip（无 Inno Setup 的机器；CI package job）
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package.ps1 -NoInstaller
# Inno Setup 缺失则失败（CI installer job）
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package.ps1 -RequireInstaller
# zip + setup.exe 的哈希/条目/包内二进制
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/verify-package.ps1
# 安装包：结构+载荷+安装/卸载（需提权提示符）
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/verify-setup.ps1
# 干净机：安装→CLI→GUI→卸载→清理（需提权提示符）
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/verify-install.ps1 -Setup dist\recraft-v<version>-windows-x64-setup.exe
```

版本来自 workspace `Cargo.toml` 的 `version`；可用 `-Version` 覆盖。`dist` 里上一次运行的
`*-setup.exe` / `*.msi` 会在构建前清掉，避免留下 `SHA256SUMS.txt` 没有覆盖的陈旧产物
（`*.msi` 是 0.3.0 及更早的 WiX 产物）。

## Inno Setup 安装器

`packaging/inno/recraft.iss`（Inno Setup 6.3+）取代了 0.3.0 及更早的 WiX v5 MSI。整体行为
沿用 MSI：按机器安装、自有的向导横幅/图标、开始菜单快捷方式、“应用和功能”登记项、`.rcraft`
工程关联、App Paths、默认应用能力登记，以及安装结束可选启动。

- **一个安装包两种语言**：`[Languages]` 里是 `english`（Inno 自带 `Default.isl`）与
  `chinesesimplified`（`packaging/inno/languages/ChineseSimplified.isl`）。启动时 Setup 按系统
  UI 语言预选，并**总是**显示选择语言对话框（`ShowLanguageDialog=yes`）；静默安装用
  `/LANG=chinesesimplified` 或 `/LANG=english`。中文翻译文件来自社区（Kira 维护，MIT），
  见 `NOTICE.md`。`scripts/package.ps1` 不再有 `-Culture` 参数。
- **按机器安装**：`PrivilegesRequired=admin`、`ArchitecturesAllowed=x64compatible`，默认
  `%ProgramFiles%\ReCraft`，一次 UAC 提示；开始菜单快捷方式和 HKLM 卸载登记项都按机器写。
  免提权的按用户使用场景仍由便携 zip 承担。
- **选择安装路径**：始终显示目标目录页（`DisableDirPage` 保持默认的 `no`），默认
  `{autopf}\ReCraft`；静默安装用 `/DIR="D:\Tools\ReCraft"`。
- **附加任务页**：三个复选框，默认全勾，均可不选（`checkedonce`，升级时沿用上次选择）：
  - `addtopath`：把安装目录追加到**系统** PATH。实现是 `[Code]` 在文件落地后追加
    （`NeedsAddPath` 去重，空 PATH 也能处理），卸载时凭 `HKLM\Software\ReCraft\PathEntry`
    标记只删自己那一段，并把 PATH 按 `REG_EXPAND_SZ` 写回。
  - `desktopicon`：公共桌面上的 `ReCraft.lnk`。
  - `contextmenu`：`HKLM\Software\Classes\*\shell\ReCraft` 的经典 shell 谓词（“用 ReCraft
    打开”，图标取 `recraft.exe`，命令 `"{app}\recraft.exe" "%1"`）。它只是并列的动词：不改
    默认打开方式，也不抢 `.exe`/`.dll` 的关联。Windows 11 的经典动词收在“显示更多选项”
    （Shift+F10）里；新式右键菜单要打包的 `IExplorerCommand`，未签名安装器不做。
- **开始菜单**：一个 `ReCraft` 文件夹，内含 `ReCraft`（GUI）与 `ReCraft 命令行`
  （`cmd.exe /k cd /d "{app}"`，英文向导下叫 `ReCraft CLI`）。开始菜单快捷方式无条件创建。
- **文件关联与 App Paths**：`.rcraft` → `ReCraft.Project`（GUI 接受 argv[1]，见
  `crates/recraft-ui/src/main.rs`），`Applications\recraft.exe` 的 FriendlyAppName /
  SupportedTypes，GUI 与 `recraft-cli.exe` 的 App Paths（`Win+R` 输入 `recraft` /
  `recraft-cli`）。默认项仍由用户在“设置 → 默认应用”里决定。
- **运行时检查**：`InitializeSetup` 检查 64 位 `System32\vcruntime140.dll`（用
  `{sysnative}`，因为 Setup 是 32 位进程）；缺 VC++ 2015–2022 可再发行组件时直接给出下载地址，
  而不是装完打不开。
- **向导外观**：`scripts/package.ps1` 从 `assets/recraft.png` 生成 240×459 与 55×55 的 PNG
  （`WizardImageFile` / `WizardSmallImageFile`）；`SetupIconFile` 用 `assets/recraft.ico`。
- **卸载**：`unins000.exe` 删除安装目录、开始菜单文件夹、桌面快捷方式、App Paths、
  Capabilities、`.rcraft`、右键菜单谓词与 `Software\ReCraft`；`%LOCALAPPDATA%\ReCraft` 保留
  （布局/主题与最近项目）。
- **从 MSI 迁移**：Inno Setup 用独立的 `AppId`，不会接管旧 MSI。装新安装包前先在“已安装的
  应用”里卸载 0.3.0 及更早的 MSI；发布说明里要写这一句。
- **获取 Inno Setup**：`winget install JRSoftware.InnoSetup`，或从
  <https://jrsoftware.org/isdl.php> 下载安装；`scripts/package.ps1` 依次查
  `INNO_SETUP_HOME`、PATH 上的 `ISCC.exe`、标准安装目录和 Inno Setup 的卸载登记项。低于 6.3
  的编译器不支持 `x64compatible`，脚本会跳过并在 `-RequireInstaller` 时报错。
- **手动编译**（在仓库根目录执行；相对路径以脚本所在目录 `packaging\inno` 为基准）：
  ```powershell
  ISCC.exe /DAppVersion=0.3.0 /DAppVersionNumeric=0.3.0.0 `
    /DBinDir=..\..\dist\ReCraft-0.3.0 /DOutputDir=..\..\dist `
    /DOutputBaseFilename=recraft-v0.3.0-windows-x64-setup `
    packaging\inno\recraft.iss
  ```
- **静默安装/卸载**：
  ```powershell
  .\recraft-v0.3.0-windows-x64-setup.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- `
    /LANG=chinesesimplified /DIR="D:\Tools\ReCraft" `
    /TASKS="addtopath,desktopicon,contextmenu"
  # 只关掉某一项：/MERGETASKS="!addtopath"；全不选：/TASKS=""
  & "$env:ProgramFiles\ReCraft\unins000.exe" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART
  ```
- **`scripts/verify-setup.ps1`**：
  - 静态检查（免提权，`-SkipInstall`）：setup.exe 的 MZ 头与版本资源、`SHA256SUMS.txt` 里的
    哈希、`recraft.iss` 的 18 项结构断言（两种语言、per-machine、默认目录、三个任务、
    `.rcraft`、App Paths、Capabilities/RegisteredApplications、右键谓词、VC++ 检查、
    卸载显示名）。
  - 完整检查（需提权）：三个静默安装场景——(1) 临时目录 + 只勾桌面/右键（PATH 关），
    (2) 临时目录 + 全不勾，(3) 默认目录 + 全勾；每次都逐字节比对载荷，检查快捷方式
    （含按语言变化的 CLI 快捷方式名）、注册项、PATH 条目、右键谓词，运行装好的 CLI，再静默
    卸载并断言目录/快捷方式/PATH/注册项全部恢复。两种语言都会跑到。
  - 本机普通提示符下用 `-SkipInstall`；完整流程在 CI installer job（runner 自身提权）或提权
    提示符里跑。

### GPUI 预览安装包

`packaging/inno/recraft-gpui.iss` 是 gpui-kit 预览版自己的 Inno Setup 安装器，
`scripts/package-gpui.ps1` 生成 `dist/recraft-gpui-v<version>-windows-x64-setup.exe`，哈希写进
`dist/SHA256SUMS-gpui.txt`：

- 独立 `AppId`、`%ProgramFiles%\ReCraft GPUI`、`Software\ReCraft GPUI`，可与产品版并存，
  卸载互不影响；
- 两种向导语言（简体中文/English）、可选安装目录、可选桌面快捷方式、可选 `.rcraft` 右键菜单；
  **没有 PATH 选项**：预览版只有 GUI，不安装 `recraft-cli`；
- 只登记 `OpenWithProgids` 与默认应用能力，不改产品版占用的 `.rcraft` 默认 ProgId；
- 静默安装：`/VERYSILENT /LANG=chinesesimplified|english /DIR="..." /TASKS="desktopicon,contextmenu"`，
  卸载：`"%ProgramFiles%\ReCraft GPUI\unins000.exe" /VERYSILENT`；
- `scripts/verify-gpui-setup.ps1` 检查静态结构，并跑三种安装/卸载场景（两种语言、任务开关、
  默认目录），每次断言载荷逐字节一致、PATH 未被修改、卸载后全部清理。

## CI

- `package` job（windows-latest）：release 构建 → `scripts/package.ps1 -NoInstaller` →
  `verify-package.ps1` → 上传 `recraft-windows-x64`（zip + SHA256SUMS）。
- `installer` job（windows-latest，runner 自身已提权）：安装最新 Inno Setup →
  `scripts/package.ps1 -RequireInstaller` → `verify-package.ps1` →
  `verify-setup.ps1`（结构/载荷 + 三种安装→CLI→卸载）→ 上传
  `recraft-windows-x64-setup`（setup.exe + SHA256SUMS）。
- `gpui-preview` workflow（windows-latest）：构建/测试预览版 → 安装 Inno Setup →
  `scripts/package-gpui.ps1 -NoBuild -RequireInstaller` → `verify-gpui-setup.ps1` →
  上传 `recraft-gpui-preview`（zip + setup.exe + SHA256SUMS-gpui）。
- `release` workflow（tag）复用同一套 step，`gh release create` 的附件是
  `dist/*.zip dist/*-setup.exe dist/SHA256SUMS.txt`。

## 本机验证（2026-12-09，改用 Inno Setup 后）

Inno Setup 6.7.3（临时解压的便携副本，用 `INNO_SETUP_HOME` 指定）：

```
[package] iscc build (setup.exe, Inno Setup 6.7.3)
[package] setup: dist\recraft-v0.3.0-windows-x64-setup.exe (14.9 MiB)
[package] PASS
[verify] SHA256SUMS matches recraft-v0.3.0-windows-x64.zip
[verify] setup.exe SHA256 + PE/version resources OK (recraft-v0.3.0-windows-x64-setup.exe, 14.9 MiB)
[verify] analyze/decompile/AI/metrics OK (functions=506)
[verify] PACKAGE PASS
[setup] structure OK (18 installer checks, two languages, per-machine)
[setup] PASS (static structure)          # -SkipInstall：本机提示符未提权
```

安装/卸载路径另用同一份 `recraft.iss` 的按用户测试副本（仅把 `PrivilegesRequired` 改成
`lowest`、注册根改成 HKCU，用于免提权环境）跑通：中文与英文向导各装一次，文件/开始菜单/
桌面/右键谓词/PATH 条目/App Paths/Capabilities/`.rcraft` 全部正确，`/TASKS=""` 时三个可选项
都不落地，卸载后目录、快捷方式、PATH 条目和注册项全部清掉。正式发布包的 per-machine
安装→CLI→卸载由 CI installer job 与提权提示符复验；发布前建议在干净 Win10/Win11 各跑一次。

gpui 预览安装包（2026-12-11）同样用 Inno Setup 6.7.3 打包：

```
[package-gpui] iscc build (setup.exe, Inno Setup 6.7.3)
[package-gpui] setup: dist\recraft-gpui-v0.3.0-windows-x64-setup.exe (10.8 MiB)
[gpui-setup] structure OK (18 installer checks, two languages, per-machine, no PATH)
[gpui-setup] PASS (static structure)     # -SkipInstall
```

用同一份 `recraft-gpui.iss` 的按用户副本实测：中文 + 桌面/右键任务、英文 + 全不选、
默认目录 + 全勾三种组合；开始菜单的 `ReCraft GPUI`、桌面快捷方式、ARP、App Paths、
`Applications\recraft-gpui.exe`、`ReCraftGPUI.Project`、`.rcraft` 的 OpenWithProgids、
Capabilities/RegisteredApplications、`.rcraft` 右键谓词都正确，机器 PATH 未被修改，卸载后
全部清理。正式 per-machine 安装/卸载由 `gpui-preview` workflow 的
`verify-gpui-setup.ps1` 复验。

2026-12-13 按 HEAD `0ea6e59` **重新构建**（不带 `-NoBuild`）：产品 `recraft.exe` 00:33、
`recraft-cli.exe` 00:32、setup 14.9 MiB；GPUI `recraft-gpui.exe` 00:42、setup 10.8 MiB。
`verify-package.ps1` 与两个安装器的 `-SkipInstall` 结构检查均 PASS。此前 12-11 的本地包
用 `-NoBuild` 打的是旧二进制（11-22 / 12-01），已被本次产物覆盖。

MSI 时代的完整干净机记录（2026-11-12，0.2.0 发布前）保留在 git 历史与
[CHANGELOG](../CHANGELOG.md) 的 0.1.0/0.2.0 节：当时验证的是 MSI 的静默安装、GUI 启动、卸载
清理与 PATH 恢复；安装器换掉后，对应的断言已迁到 `verify-setup.ps1` / `verify-install.ps1`。

## 发布清单

下面是 0.3.0 这一轮的清单（版本号已经用户确认）；换版本时把 `0.3.0` / `v0.3.0` 整体替换即可。
每步都必须做完才进下一步，前一步不过不要在后一步上打补丁。

### 0. 前置

- 版本号已由用户拍板：**0.3.0**。没有这句话不动 `Cargo.toml`、不打标签、不建 Release。
- 工作区干净（`git status --short` 只剩本轮要提交的改动），本地提交全部就绪。
- `git ls-remote --tags origin` 确认远端只有 `v0.1.0` / `v0.2.0`，新标签不会与历史号冲突
  （开发中期的 0.3.x/0.4.x 是已作废的本地标签，从未推送）。
- Inno Setup 6.3+ 已安装（`ISCC.exe` 可被 `package.ps1` 找到）。

### 1. 全量门禁

```powershell
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

```powershell
# 反编译器三层：lint → golden → metrics，任一层解释不通就停
# 用 debug 产物：这一轮还没打包，别误用 dist 里上一轮遗留的 release 二进制
target\debug\recraft-cli.exe lint     <project>
target\debug\recraft-cli.exe golden  <project> --dir tests/golden\<set> --check
target\debug\recraft-cli.exe metrics <project>
```

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\e2e.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\bench-large.ps1
```

`e2e.ps1` 与 `bench-large.ps1` 默认拿 `notepad.exe` 当样本（`-PEFile` 可换），自己造 1 GiB
overlay，不依赖语料；三层门禁用的语料工程由 `corpus\build.ps1` 生成（需 MSVC）。CI 对应的
job：`check`（Windows）、`core`（Linux）、`licenses`、`package`、`installer`。

### 2. 版本与文档

- `Cargo.toml` 的 workspace `version` 改成目标版本：14 个 crate 全部继承，`Cargo.lock` 里
  对应条目随之刷新，改完 `cargo build -p recraft-ui -p recraft-cli` 确认 lock 已更新。
- `CHANGELOG.md`：`## [Unreleased]` 改成 `## [<version>] - <发布日>`，标题下补一句总述
  （照 0.2.0 段的体例），文末补链接定义
  `[<version>]: https://github.com/qux-bbb/ReCraft/releases/tag/v<version>`。
- **打包前先把这一版的那一节定稿。** 节内顺序固定 `新增 → 变更 → 修复 → 界面`（与 0.2.0 节
  和 Keep a Changelog 一致），措辞与对外口径（例如说明里不写具体 IDA 版本号）也一并确认：
  `dist` 里的 zip/setup 会带走打包那一刻的 `CHANGELOG.md`，发布后再改仓库只会留下「说明已改、
  包内仍旧」——tag 与附件不可回改，真要一致就得重打产物、换 `SHA256SUMS.txt` 并替换已发布的
  附件。
- 状态行口径：`README.md`、`README.en.md`、`docs/FAQ.md`、`docs/M4.md`（`docs/ROADMAP.md`
  的发布记录留到第 6 步，等打包有了体积再写）。
- 本文档与 README 里 dist 文件名示例跟着换成目标版本。
- **不改**历史叙述里的旧版本号：`docs/DECBENCH.md`、`docs/UI.md`、
  `docs/adr/ADR-015-decoder-abstraction.md`、`docs/ROADMAP.md` 的波次记录都是历史事实。
- 如果这一版是**首次带 Inno Setup 安装包**（0.3.0 是 MSI 的最后版本），发布说明要写“先卸载
  旧 MSI 再装 setup.exe”，并在本文件与 README 的迁移说明上保持一致。

### 3. 打包

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\package.ps1 -RequireInstaller
```

产物：`dist\ReCraft-<version>\`（绿色目录，含 `VERSION.txt`）、
`dist\recraft-v<version>-windows-x64.zip`、同版本 `-setup.exe`、`dist\SHA256SUMS.txt`（含两个
exe）。CI 侧同一件事由 `package` / `installer` 两个 job 完成。

### 4. 验证

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\verify-package.ps1
# 无需提权：安装器结构与哈希
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\verify-setup.ps1 -SkipInstall
# 需提权提示符：结构 + 载荷 + 三种安装/卸载
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\verify-setup.ps1
# 干净机：安装→CLI→GUI→卸载→清理
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\verify-install.ps1 -Setup dist\recraft-v<version>-windows-x64-setup.exe
# 优先用 target\release 的二进制，断言 MCP serverInfo
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\demo.ps1
```

再手工过两处本版新增项：向导启动时的**语言选择**（中文/English 各走一遍）、三个附加任务
默认全勾且桌面图标/右键菜单/PATH 真的出现；任选一个文件右键确认“用 ReCraft 打开”
（Windows 11 在“显示更多选项”里）。

### 5. 推送与发布

```powershell
git push origin main
git tag -a v<version> -m "ReCraft <version>"
git push origin v<version>
gh release create v<version> --notes-file <notes.md> dist/*.zip dist/*-setup.exe dist/SHA256SUMS.txt
```

- Release notes 用 CHANGELOG 的目标版本节；临时文件必须 UTF-8 无 BOM
  （PS 5.1 的 `>` 会写成 UTF-16 或 GBK）。
- 明确 AGPL-3.0-only（`LICENSE` / `README`），发布物**不含任何样本二进制**。
- 发布物保持未签名（2026-11-14 决定），完整性凭据只有 `SHA256SUMS.txt`；
  若将来重启签名，`signtool` 签两个 exe 与 setup.exe（Inno Setup 的安装包可直接签名）后重打
  产物并更新校验和。

### 6. 发布后

- Release 页面三个附件齐全，且与 `SHA256SUMS.txt` 对得上。
- `docs/ROADMAP.md`、`docs/M4.md` 补产物体积与日期。
- 新开一个空的 `## [Unreleased]` 供下一批累积。

### 已知坑

1. **Inno Setup 必须 6.3+**：`x64compatible` 和现代向导都是 6.3 起才有的；旧编译器会在
   `ArchitecturesAllowed` 上报错。`package.ps1` 查不到版本时按可用处理，编译失败会给出
   “version 6.3 or newer is required”。
2. **静默安装的选项是 `/TASKS`，不是 MSI 属性**：`ADDTOPATH=0` / `DESKTOPSHORTCUT=0` /
   `CONTEXTMENU=0` 已不存在；用 `/TASKS=""` 全不选或 `/MERGETASKS="!addtopath"` 逐项关。
   `/TASKS` 只对本次安装生效，升级时 `checkedonce` 沿用上次选择。
3. **本机只有 PS 5.1**：一律 `powershell -NoProfile -ExecutionPolicy Bypass -File`；
   脚本里写文件用 `[System.IO.File]::WriteAllText` + `UTF8Encoding($false)`，
   不要用 `>` / `Set-Content`（GBK 会把中文写成 mojibake）。
4. **`package.ps1` 会清 `dist` 里上一轮的 setup/msi**，但 `artifacts\` 下从 CI 下载的产物
   要手清，别混进 Release。
5. **Inno Setup 的 `AppVersion` 可以带预发布后缀，版本资源必须是数字四段**：`package.ps1`
   把 `1.2.3-rc.1` 的版本资源写成 `1.2.3.0`，向导和“应用和功能”仍显示完整版本。发纯数字
   版本最省事。
6. **PATH 是系统 PATH**：安装时追加、卸载时按标记删除；卸载会用 `RegQueryStringValue` 读
   PATH 并以 `REG_EXPAND_SZ` 写回，`%SystemRoot%` 这类变量可能被展开成实际路径（语义不变）。
   `verify-install.ps1` 比较的是展开后的值。
7. **中文 `.isl` 是第三方 MIT 文件**：保留其文件头和 `NOTICE.md` 的署名，不要给它加
   AGPL SPDX 头；`check-license.ps1` 只要求 `.iss` 带 SPDX。

**版本号由用户拍板**：`Cargo.toml` 的 `version` 每次改动、每个标签、每次 GitHub Release 前
都必须先得到用户的明确同意，不得自行推进版本号（2026-11-15 约定；此前的 0.2.0→0.4.1 中间
版本号因此被收回成单一的 0.2.0）。**0.3.0 已于 2026-11-22 经用户确认**，用于 0.2.0 之后的
这一批。

## 限制

- 没有代码签名（2026-11-14 决定废弃）；SmartScreen 会提示，按 README 的步骤绕过。
- 未做增量/自动更新；未做 MSIX。安装包只有 Inno Setup 的 setup.exe 一种（按机器安装，需
  管理员）；免提权场景用便携 zip。
- 从 0.3.0 及更早的 MSI 升级不会自动接管：先卸载旧 MSI，再装 setup.exe。
- PATH 默认加入**系统** PATH（附加任务里可取消），卸载时移除；桌面快捷方式默认创建
  （可取消）。开始菜单快捷方式始终创建。
- 卸载不删除 `%LOCALAPPDATA%\ReCraft`（布局/主题与最近项目），那是按用户的个人数据。
- 构建安装包依赖 Inno Setup 6.3+；发布前用 CI installer job 或 `verify-setup.ps1` 复验。
