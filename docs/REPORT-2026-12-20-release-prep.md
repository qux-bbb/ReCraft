# ReCraft 发版前准备报告（2026-12-20）

> 范围：按用户 2026-12-20 的选择「先不发布，只做发版前准备」执行：跑发版门禁、整理下一版
> CHANGELOG 草稿、记录剩余动作。**本轮不改版本号、不打标签、不建 GitHub Release、不重打 `dist/`，
> 也不推送远端。** 基线为 `main` 的 `9d80033`；当时工作区干净、本地领先 `origin/main` 14 个提交。

## 1. 结论

- 代码侧门禁通过：格式、clippy、workspace 测试、UI 本地夹具测试、反编译器 lint / golden /
  metrics、e2e、1 GiB 性能门禁、许可证与文档链接检查均为通过。
- 反编译三层门禁：8 套夹具共 **919 份 golden 全过**；lint 覆盖 8910 份 L1/L2 文本 **0 findings**；
  notepad 结构化 **498/506（98.4%）**、Go 全量 **2998/3261（91.9%）**。
- 修好了一处 e2e 脚本自身的断言（它按固定字段顺序匹配 MCP 响应）；修后 e2e 在隔离的
  `LOCALAPPDATA` 下 `E2E PASS`。
- 下一版 `CHANGELOG.md` 的 `[Unreleased]` 已整理成可定稿草稿：补了总述与本轮漏记的条目，
  清掉具体的 IDA 版本号和过渡期「gpui 预览」措辞；**标题仍是 `[Unreleased]`，版本号与日期待定**。
- 尚不能直接发布：版本号与发布日期待用户拍板；本机没有 Inno Setup 6.3+（找不到 `ISCC.exe` /
  `INNO_SETUP_HOME`），新安装包未在本机构建与验证；正式发布前仍需走打包、安装器复验与远端 CI。

## 2. 门禁结果

| 门禁 | 结果 | 备注 |
|---|---|---|
| `cargo fmt --all -- --check` | 通过 | |
| `cargo clippy --workspace --all-targets -- -D warnings` | 通过 | 仅既有 manifest `unused_dependencies` 警告，不失败 |
| `cargo test --workspace` | **829 passed / 0 failed / 17 ignored**（32 套） | ignored 为本地夹具、手动基准与联网握手等显式用例 |
| `cargo test -p recraft-ui --bin recraft -- --ignored` | **11 passed / 0 failed** | UI 本地 notepad / crackme 夹具用例 |
| `cargo build -p recraft-ui -p recraft-cli` | 通过 | debug 二进制 |
| `cargo build --release -p recraft-ui -p recraft-cli` | 通过 | 供发版烟测使用；未重打 zip / setup |
| `scripts/smoke-ui.ps1` | 见 §2.1 | release 二进制启动、打开工程并渲染一帧 |
| `scripts/demo.ps1` | `DEMO PASS` | release 二进制，默认 31 函数语料，耗时 8.3 秒 |
| `scripts/e2e.ps1` | `E2E PASS` | 需隔离 `LOCALAPPDATA`，见 §4 |
| `scripts/bench-large.ps1`（1 GiB） | `PASS` | import **4.46 s**（上限 120 s）、analyze **0.14 s**（上限 5 s）、峰值 **3.7 MiB**（上限 512 MiB） |
| `scripts/check-license.ps1` | 通过 | 112 个源文件带 SPDX 头、6 个法务文件、NOTICE 覆盖直接依赖 |
| `scripts/check-docs.ps1` | 通过 | 100 个相对链接、52 个文件（本轮新增报告后重跑） |

日志保存在本地 `artifacts/release-prep-2026-12-20/`（该目录不随发布物提交）。

### 2.1 release 构建与烟测

- `cargo build --release -p recraft-ui -p recraft-cli`：通过，耗时 2 分 20 秒；
  `target/release/recraft.exe` 42,403,840 字节（16:08:04），`recraft-cli.exe` 17,246,720 字节（16:06:52）。
- `scripts/smoke-ui.ps1`（不带工程）：通过，`PASS: the UI rendered a frame (146,394 bytes)`。
- `scripts/demo.ps1`（release 二进制，默认语料）：通过，`DEMO PASS`，耗时 8.3 秒。

## 3. 反编译器三层门禁

顺序：先用当前 debug `recraft-cli analyze` 重跑各夹具，再 `lint` → `golden --check` → `metrics`。
`metrics` 统一用 `--max-functions 0`（Go 全量 3261 个函数）。golden 的 `--limit` 与仓库快照一致。

| 夹具 | 函数 | golden 通过 | lint 检查文本 | 结构化 | 指令覆盖率 | goto 回退函数 |
|---|---:|---:|---:|---:|---:|---:|
| `.tmp/notepad.rcraft` | 506 | 506 / 506 | 1012 | 498（98.4%） | 99.7% | 8 |
| `.tmp/crackme.rcraft` | 495 | 160 / 160 | 990 | 462（93.3%） | 98.6% | 33 |
| `.tmp/corpus.rcraft` | 31 | 31 / 31 | 62 | 31（100.0%） | 97.4% | 0 |
| `.tmp/corpus86.rcraft` | 32 | 32 / 32 | 64 | 32（100.0%） | 97.6% | 0 |
| `.tmp/go.rcraft` | 3261 | 60 / 60 | 6522 | 2998（91.9%） | 99.0% | 263 |
| `.tmp/elf-corpus/elf.rcraft` | 52 | 52 / 52 | 104 | 51（98.1%） | 99.4% | 1 |
| `.tmp/elf-corpus/elfcpp.rcraft` | 23 | 23 / 23 | 46 | 23（100.0%） | 100.0% | 0 |
| `.tmp/elf32lib.rcraft` | 55 | 55 / 55 | 110 | 54（98.2%） | 95.2% | 1 |
| **合计** | **4455** | **919 / 919** | **8910 文本，0 findings** | | | |

说明：

- `.tmp/w3-notepad.rcraft` 是本机 Windows 11 的 notepad.exe 重新分析出的工程，与仓库快照所用的
  notepad 构建不同；对它 `golden --check` 会得到 `checked: 506, missing: 8, mismatched: 45`，这是
  2026-12-14 已记录的已知假差异，不是本轮回归。canonical notepad 夹具用 `.tmp/notepad.rcraft`
  （`.tmp/np-fresh.rcraft` 同样 506/506 全过）。
- `.tmp/notepad.rcraft` 对应的 notepad 结构化率从 97.8%（495/506）提升到 98.4%（498/506）。
- 六套 lint 是 notepad、crackme、corpus、corpus86、go、elf 家族；合计 8910 份 L1+L2 文本 0 findings。

## 4. 本轮发现与处理

1. **e2e 的 MCP 响应匹配假设了字段顺序（已修）。** `scripts/e2e.ps1` 的 stdio 截断校验用
   `$_.StartsWith('{"id":4,')` / `'{"id":5,'` 选响应，但 `recraft-mcp` 实际输出为
   `{"jsonrpc":"2.0","id":4,…}`，首次运行因此在 `[11/11] MCP stdio` 失败。已改为把每行 JSON
   解析后按请求 `id` 匹配（`($_ | ConvertFrom-Json).id -eq 4/5`）；断言仍检验 `count` /
   `truncated` / `total` / `total_lines`。修后 MCP stdio、HTTP、AI 步骤都跑到并通过。
2. **e2e 的 AI 步依赖干净用户配置（运行方式，不是产品缺陷）。** 本机
   `%LOCALAPPDATA%\ReCraft\ai-settings.json` 已配置 DeepSeek，`ai provider` 不会输出脚本期望的
   `state=disabled`。本次用临时 `LOCALAPPDATA` 启动 e2e，模拟干净用户环境后 `E2E PASS`；
   未改动用户真实配置。CI 干净环境天然满足该前提。
3. **Inno Setup 工具链缺失。** 当前 PATH 没有 `ISCC.exe`，也没有 `INNO_SETUP_HOME` 或标准目录
   安装；因此未执行 `scripts/package.ps1 -RequireInstaller`、`verify-setup.ps1`。`dist/` 仍是
   0.3.0（12 月 15–16 日）的旧产物，本轮未动。

## 5. CHANGELOG 草稿改动

`CHANGELOG.md` 的 `## [Unreleased]` 仍未定版，已做：

- 在节首补了总述（gpui 成为唯一界面、Inno Setup、结构化 98.4%、AI 助手 / MCP）。
- 补记本轮 Unreleased 漏掉的内容：
  - AI 助手流式多轮交互（实时刷新、思考块、拖选复制、记录滚动、多行输入、Enter 发送 /
    Shift+Enter 换行、粘贴、未打开工程提示、主题配色）；
  - gpui 产品版补齐的常用工作流（打开/拖放、最近工程、主题、UI 缩放、Tab 切换、字符串编辑/
    隐藏、`U` / `A`、重新分析）；
  - 反编译器有界无环局部节点复制 Phase 1（notepad 495→498/506，Go 2994→2998/3261）；
  - 函数窗口固定列宽与横向滚动条；
  - 循环出口尾复制重复修复与立即数地址跟随修复。
- 清掉对外稿里的具体 IDA 版本号与「gpui 预览」等过渡措辞；把 MCP 面板设置位置从过时的
  `layout.json` 更正为 `gpui-state.json` 的 `mcp` 键；删除从未发布的 gpui 预览独立安装包条目。
- 定版时还需要：`[Unreleased]` 改为 `## [<version>] - <date>`；在文末加 Release 链接定义；
  如需要可再把纯界面项细分到 `### 界面`（本轮保持 `新增 → 变更 → 修复` 三组）。

## 6. 正式发布前尚需完成（用户拍板版本后）

1. **版本与文档**：确定版本号与日期；改 workspace `Cargo.toml` 的 `version` 与 `Cargo.lock`；
   更新 README / README.en / docs/FAQ / docs/M4 的状态行与文件名示例、docs/RELEASE.md 的示例；
   定稿 CHANGELOG 标题、日期、链接。当前 README 已在描述「下一次打包」的 Inno Setup 安装包，
   但顶部仍写 0.3.0 已发布——这是定版时必须一并收口的文档口径。
2. **打包与安装器**：安装 Inno Setup 6.3+（或依赖 CI installer job），运行
   `scripts/package.ps1 -RequireInstaller`，生成 zip + setup.exe + `SHA256SUMS.txt`；
   `verify-package.ps1`、`verify-setup.ps1 -SkipInstall`、提权/CI 的完整 `verify-setup.ps1`、
   `verify-install.ps1`、`demo.ps1` 与 release `smoke-ui.ps1` 全部复验。旧 0.3.0 及更早 MSI
   需在发布说明提示先卸载旧 MSI。
3. **远端与发布**：推送本地提交并确认 CI 五类 job 全绿；打 `v<version>` 标签（推送 tag 只触发
   构建）；按 `docs/RELEASE.md` §5 用 CHANGELOG 目标版本节生成 UTF-8 无 BOM 的 notes；手动
   `gh release create` 上传 zip、setup.exe、`SHA256SUMS.txt`，核对三个附件与哈希。
4. **发布后**：在 ROADMAP / M4 补产物体积与日期，重开空的 `[Unreleased]`。

## 7. 本轮工作区改动

- `scripts/e2e.ps1`：MCP 截断响应按解析后的请求 `id` 匹配。
- `CHANGELOG.md`：整理 `[Unreleased]` 草稿（详见 §5）。
- 本报告 `docs/REPORT-2026-12-20-release-prep.md`。
- 未修改 `Cargo.toml` / `Cargo.lock`、未创建标签、未创建 Release、未重打 `dist/`。
