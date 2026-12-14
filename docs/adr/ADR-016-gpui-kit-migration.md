# ADR-016: 把 GUI 从 egui 迁到 gpui-kit（平行 crate，egui 冻结）

- 状态：**已完成**（2026-11-29 决定；2026-12-14 按 [ADR-019](ADR-019-retire-egui.md) 退役 egui）
- 相关：ADR-001（headless core）、ADR-002（egui 选型）、ADR-012（多窗口）
- 实验：`spike/gpui-grid`、`spike/listing-vh`、`spike/egui-grid`

## 背景

ADR-002（2026-10-22）用一次 headless spike 选了 egui，理由是自绘网格/CFG 的即时模式成本可控、全 Rust 无 webview、许可干净。2026-11-27 与 11-29 又做了两次对照实验：

| 实验 | 结果 |
|---|---|
| `spike/gpui-grid` | gpui-kit 0.11.0 在本机（Intel UHD 750）起窗口、渲染 20 万行，599 帧 0 丢帧；树构建 p95 0.57 ms |
| `spike/listing-vh` | egui 变高行（1–6 行/项）200k 项 p95 **1.04 ms**，与固定行高**完全相同**；行内 `TextEdit` + IME preedit/commit 均正常 |

也就是说，**“egui 在密集变高列表上撞架构天花板”这一论据没有复现**。迁移的决定因此不是性能驱动的，而是产品方向与长期形态的选择：gpui-kit 提供现成的表格/停靠/Rope 编辑器/AccessKit/多窗口，项目所有者选择把 UI 押在这条线上。

本 ADR 记录的是**决定与迁移方式**，不是对 ADR-002 测量结论的否定：ADR-002 的测量仍然有效，它只是不再作为选型依据。

## 决策

1. **并行新建 `crates/recraft-ui-gpui`**，产出 `recraft-gpui.exe`；现有 `crates/recraft-ui`（`recraft.exe`）保持不动，作为可回退的产品形态。
2. **egui 侧冻结**：迁移期间不再加新功能、不做重构；只有阻断性缺陷经明确同意后修。
3. **第一个里程碑是全量对齐**：12 个 dock 面板 + AI 侧栏、菜单与命令面板、对话框、快捷键、文本选择/复制约定、双语、布局持久化、状态栏、MCP 面板。不做“只搬一个视图就交付”的中间版本。
4. **依赖钉死** `gpui-kit = "=0.11.0"`（gpui-pre 0.3.14）。升级是一次显式的、带回归证据的动作，不允许随 `cargo update` 漂移。
5. 迁移期间 `crates/recraft-ui-gpui` **不加入产品 workspace**（根 `Cargo.toml` 的 `exclude`），因此 `cargo build/test --workspace` 与 CI 的耗时不受 gpui 的 ~850 个包影响。构建方式是
   `cargo build --manifest-path crates/recraft-ui-gpui/Cargo.toml`。

## 为什么平行 crate

- 分析核心不依赖 GUI（ADR-001）：`recraft-core` / `recraft-decompile` / `recraft-query` / CLI / MCP 一行都不用改，风险全部收敛在 UI 层。
- gpui-kit 是 0.x、周更节奏；放在产品 workspace 里，一次上游破坏会让主线停摆，也会把 CI 从分钟级拖到十分钟级。
- 切换点可以是一次显式的“默认 exe 换名”，而不是一次大合并。

## 迁移顺序

| 阶段 | 内容 | 状态 |
|---|---|---|
| S1 | 外壳骨架：窗口、菜单条、dock、状态栏、12 个 pane 的 id/title 与占位体 | **本提交** |
| S2 | 反汇编视图：虚拟化行、逐 token 着色、选区、`Ctrl+C`、光标行 | **已完成**（`src/disasm.rs`，含 2 个 headless 回归） |
| S3 | 会话接入：打开项目、字符串 hints、行窗口翻页、函数/字符串/名称/段 列表 | **已完成**（`src/workspace.rs`；导入/导出仍占位） |
| S4 | 伪代码视图（`recraft_decompile::pseudocode_l2`，行可点击跳反汇编） | **已完成**；交叉引用窗口留到 S5 |
| S4b | 侧栏列表横向溢出修复（flex `min-width: auto`） | **已完成** |
| S5 | 交互面：水平滚动、交叉引用窗口（`X`/`Ctrl+J`）、命令总线、`G`/`N`/`;` 快速输入条、改名/注释写回并重载、`Ctrl+P` 命令面板、**右键菜单**（六项，与面板同一套动作）、导入/导出/输出面板与动作日志 | **完成**；右键菜单跟随点击位置。`CopyFocus` 在 gpui 侧无对应物（标签不可选中，`Ctrl+C` 只归列表），记为不适用 |
| S6 | 图视图：`build_cfg` + 分层布局、块卡可点击跟随、边按类型着色、`>400` 块明示不绘制、滚轮平移 + `Ctrl+滚轮` 缩放（视口状态在 Workspace，pane 无状态） | **完成**；概览缩略图与拖拽平移待做 |
| S7 | 主题令牌、窗口/图形状态持久化、中英外壳（菜单/状态栏/预览标记 + `中/EN` 切换并记忆） | **部分完成**；面板标题、日志与对话框文案仍为中文（等 `panel_name` 稳定键），dock 树持久化需要 `PanelRegistry`，两者并入 S10 |
| S7b | `gpui-state.json` 容错：读取时剥掉 UTF-8 BOM（PowerShell `Out-File` 会写 BOM，serde 会整份解析失败） | **已完成** |
| S8 | MCP 面板（GUI 内启停、令牌、客户端片段）；AI 侧栏（消息列表 + 输入条，后台线程单独 `Session::open` 跑 `run_agent`，mpsc 流式回传工具轨迹与回答） | **完成**；MCP 面板是**独立窗口**（菜单 MCP → MCP 服务器…，与 egui 的 `egui::Window` 对应）并按 egui 面板对齐（传输二选一、端口/标准端口、自动启动、令牌轮换、写工具开关、条目的复制/保存、工具清单及其随界面语言的中文描述，设置存 `gpui-state.json`）；多轮历史与选中内容提问待做 |
| S9 | 测试基座：12 项 headless 回归（点击/拖选/Shift 扩选、`Ctrl+C` 选中与回退、`X`/`Ctrl+J`/`G`/`;`/`Ctrl+P` 分发、分页追加、图排名、i18n、调色板过滤） | **部分完成**；MCP 面板回归已补（启停/端口/传输/写工具/令牌，见 ADR-017 F3），布局往返仍待做（需要一个不依赖 `.tmp` 的工程夹具） |
| S10 | 预览发行链（打包/冒烟/workflow/README）；dock 树持久化；面板标题中英双语并**随切换即时生效**（语言放在 `Workspace` 的共享 `AtomicU8` 单元，`panel_name` 每次读它） | **完成**（2026-12-14）：gpui 版成为唯一 UI，crate 改名为 `recraft-ui`、exe 为 `recraft.exe`，见 [ADR-019](ADR-019-retire-egui.md) |

## 风险与保留

1. **上游 churn**：0.11.0 是 2026-11-23 的版本（81 天 17 个版本）。钉死版本 + 显式升级；升级前跑 S9 的回归集。
2. **IME**：headless 已证 `TextEdit` 正确处理 preedit/commit，但 Windows 输入法会话是否把候选框送到控件仍需人工验证（`spike/listing-vh` 的 `egui-vh --vh --edit` 可对照）。这是唯一没有代码化验收的项。
3. **测试基座重建**：egui 侧 185 个测试不能机械翻译；`find`/`click` 需要元素挂 `.test_support()`，每个可观测元素都要加。
4. **布局持久化换 schema**：egui 的 `SavedLayout` v6 不能复用；新格式要与旧文件共存（读到旧文件时回退默认布局），否则用户升级后丢布局。
5. **双份 UI 代码**：迁移期两个 exe 并存，任何 UI 缺陷都可能被报在错误的那一个上；状态栏已标“gpui-kit 预览”以示区分。
6. **CI 成本**：S10 之前必须把 gpui 构建挡在 CI 之外；切换时再评估是否值得为它单独开一个 job。

## 迁移期约定

- egui 侧**冻结**：不加功能、不重构；只有阻断性缺陷经明确同意才修。
- 已报未修的两个缺陷（反汇编视图双击字符串地址不跳转、crackme 的 `hint` 字符串重复）**不在
  egui 修**：随 S2/S3 在 gpui 版按正确行为实现，并各补一条回归测试。
  > **2026-12-14**：第一条落地——反汇编列表的**双击与 `Enter`** 都发
  > `Command::FollowOperand`，工作区用 `operand_target`（与 `X` 同一套 IDA 语义）解析后跳转；
  > 测试 `double_click_asks_to_follow_the_row_operand`、`enter_asks_to_follow_the_cursor_operand`、
  > `following_a_lea_operand_opens_the_string_data`（本地夹具）。`hint` 字符串重复不在本次范围。
- 两个 exe 并存期，状态栏标「gpui-kit 预览」以示区分，缺陷按 exe 归属。

## 后果

- `docs/ROADMAP.md` 的 W6/后续 UI 项改由 gpui 线承接；egui 线只处理阻断缺陷。
- ADR-002 保持“已接受”但加注：**选型已由 ADR-016 取代**，其测量数据仍作为基线引用。
- S10 于 2026-12-14 完成（[ADR-019](ADR-019-retire-egui.md)）：`recraft.exe` 现在是 gpui 版，
  egui 源码已从工作树删除。
