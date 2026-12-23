# ADR-017：gpui 预览版与 egui 产品版的功能对齐清单

- 状态：**已完成**（2026-12-01 起；2026-12-14 egui 退役后清单冻结，见
  [ADR-019](ADR-019-retire-egui.md)）
- 背景：ADR-016 的 S1–S10 把 gpui 版做到了「能看代码」的完整骨架；本清单把它推到**与 egui
  产品版功能对齐**，作为切换默认 exe 的前置检查。
- 规则：每一项都必须有「测试或截图证据」，并在本文件勾选；全部勾选后才提请切换。

## 一、清单

### A. 列表与检索

| # | 项 | egui 版 | gpui 版 | 验收方式 |
|---|---|---|---|---|
| A1 | 列表过滤框（字符串/名称/导入/导出/函数，substring） | ✅ | ✅ | 测试 `list_filter_narrows_rows_and_clears`；截图 `spike/gpui-filter.png`（字符串面板过滤 `dll` 只剩相关项）；2026-12-16 起默认只显示未激活搜索框，`Ctrl+F`/点击搜索框才激活输入，`Esc` 清空并退回列表，测试 `list_search_waits_for_ctrl_f_or_click_and_esc_closes`、`strings_search_uses_the_same_explicit_activation`、`search_menu_explicitly_activates_the_lists_search_box` |
| A2 | 菜单里的面板导航 | ✅ | ✅ | 菜单栏「视图」现在可点，下拉列出 14 个条目（13 个面板 + AI 侧栏；MCP 是独立窗口，改为在 MCP 菜单打开），点一条即聚焦并关闭菜单（复用 D5 的 `focus_pane`）；测试 `view_menu_lists_the_panes_and_focuses_one` |
| A3 | 反汇编跳转（`G`） | ✅ | ✅ | 已有测试 `g_prefills_...` |
| A4 | 交叉引用窗口（`X` / `Ctrl+J`）的 IDA 形态 | ✅ | ✅ | 双向（`X` 到 / `Ctrl+J` 出）；`X` 对光标下操作数发问（字符串/全局量/`call`/`jmp` 目标）；四列 方向/类型/地址/文本，类型 `p/j/o/r/w`，标题用符号名，当前引用标 `▶`，`Ctrl+C` 按列复制；`1/2/3` 过滤是自造交互已删。测试 `xref_window_draws_four_columns`、`ctrl_c_in_the_xref_window_copies_the_selected_row`、`listing_x_resolves_a_string_operand`、`xref_rows_carry_a_label_text_and_type_letter`、`pseudo_identifiers_keep_names_and_printed_addresses` |

### B. 导航历史

| # | 项 | egui 版 | gpui 版 | 验收方式 |
|---|---|---|---|---|
| B1 | 后退 / 前进（`Back`/`Forward`） | ✅ | ✅ | 测试 `history_records_jumps_and_steps_both_ways`（三次跳转→后退两次→前进一次→新跳转截断前向）+ `escape_raises_the_back_command`；`Esc` 后退，命令面板有「后退/前进」 |
| B2 | 最近文件列表 | ✅ | ✅ | 成功打开工程时写入 `gpui-state.json` 的 `recent`（去重、最多 8 条，启动工程也记录）；「文件 → 最近工程」在菜单项旁展开子菜单，点条目走 `load_project`，失效条目会被移除且不替换当前工程；测试 `recent_list_dedupes_and_caps`、`recent_menu_attaches_to_file_and_opens_its_project`、`project_passed_at_startup_enters_the_recent_list`、`failed_recent_project_keeps_the_current_session_and_is_removed` |

### C. 编辑与写回

| # | 项 | egui 版 | gpui 版 | 验收方式 |
|---|---|---|---|---|
| C1 | 重命名 | ✅ | ✅ | 已有 `N` 测试 |
| C2 | 常规注释 | ✅ | ✅ | 已有 `;` 测试 |
| C3 | 伪代码行尾注释（`/`） | ✅ | ✅ | 写回走 `SetComment{kind:Pseudo}`，可 `Ctrl+Z`；2026-12-17 补上迁移时丢失的显示链路：`Workspace` 用 `comments_in(Pseudo)` 读回注释，`PseudoView` 拼接行尾/续行/孤立行并预填重编辑，只把注释前的代码交给 `X`/双击/`V`。测试 `slash_prefills_the_stored_comment_and_enter_replaces_or_deletes_it`、`stored_pseudo_comments_trail_their_rows_and_orphans_come_last`、`comments_shift_display_rows_but_folding_keeps_the_cursor_on_its_row`、`literals_and_variables_inside_a_comment_are_not_code_targets`、`decompile_comment_written_from_the_pane_shows_and_undo_removes_it`；截图 `spike/gpui-pseudo.png`（旧：PseudoView 带地址列与行游标）。2026-12-07 起该视图改为 IDA/egui 的「行号槽 + C 语法高亮」，见 ADR-018 追记（十三） |
| C4 | 函数原型编辑 | ✅ | ✅ | `Y` 打开原型条（工作区从会话取当前原型预填）；测试 `y_requests_the_prototype_and_enter_writes_it_back` + 端到端 `prototype_round_trips_on_a_real_project` |
| C5 | 栈变量改名（`var_XX`） | ✅ | ✅ | 伪代码行内 `V`：解析 `var_XX`（十六进制）→ 预填 → `VarName(addr, offset, name)` → 工作区解析所属函数后执行 `RenameVar`；测试 `var_tokens_parse_as_hex_offsets`、`v_opens_the_stack_variable_bar_and_enter_emits_it` |
| C6 | 撤销 / 重做 | ✅ | ✅ | `Ctrl+Z`/`Ctrl+Y` + 命令面板两项；测试 `ctrl_z_and_ctrl_y_raise_undo_and_redo`；端到端 `undo_restores_a_rename_on_a_real_project`（真实工程改名后撤销回原名，`#[ignore]` 走本地夹具） |
| C7 | 数据定义（ApplyData/DataOp） | ✅ | ✅ | 列表内裸 `U` 是 IDA 的 Undefine：按 listing 边界覆盖当前/选区完整项，字符串同时从 Strings 隐藏，函数记录保留；`Session::undefine_listing_items` 把字节命令与隐藏命令放进一个可一次撤销、完整重做的批次。命令面板与右键的「取消定义」走同一路径，独立的取消函数不再占用 `U`；`A` 标为字符串见 E7。测试 `bare_u_undefines_the_cursor_or_whole_selection`、`u_keeps_filtering_an_open_palette`、`u_undefines_whole_items_keeps_functions_and_is_one_undo`、`u_hides_strings_and_undo_restores_the_item_and_override` |
| C8 | 结构体视图与新建 | ✅ | ✅ | 只读渲染 + 「新建结构体」表单（五槽位、添加字段、Enter 保存）；测试 `struct_rows_flatten_structs_and_fields`、`struct_draft_validates_and_builds_fields`；截图 `spike/gpui-structform.png` |
| C9 | 反编译视图内查交叉引用（`X` / `Ctrl+J` / 双击字符串） | ✅ | ✅ | `X` 与 IDA 一样先解析文本光标下的名字：局部变量（参数、声明块、改名栈变量）列出本函数的使用行（`define`/`write`/`read`/`offset`），函数/全局量/导入名/自动名/`0x…` 地址按地址查 `xrefs to`，字符串字面量经 `literals` 表换成数据地址；空白、标点、关键字、类型、寄存器仍按行地址查，未知标识符只提示状态栏。**交叉引用窗直接叠在反编译视图上，按 `X` 不切到反汇编页**：窗口期间按键归窗口（↑↓/Home/End 移窗内光标、Enter/双击跟随、`Ctrl+C` 复制行、Esc/× 关闭），伪代码行光标与选区不动；跟随代码引用留在反编译视图（同函数移光标、跨函数切函数并覆盖语句、折叠块自动展开、局部变量按行身份定位），只有数据目标退回反汇编。来源为反汇编的 `X` 仍把窗放在反汇编页并关闭另一边浮窗。`Ctrl+J` 查该行自己的引用，双击字符串跟到数据；测试 `xref_window_over_pseudocode_owns_keys_and_follows_its_row`、`xref_window_over_pseudocode_click_selects_and_double_click_follows`、`x_reflects_the_identifier_under_the_caret`、`clicking_a_local_then_x_queries_that_local`、`x_resolves_globals_addresses_literals_and_unknown_fields`、`local_xrefs_mark_definition_writes_reads_and_address_taking`、`select_address_covers_a_statement_and_expands_a_folded_block`、`xref_follow_on_a_local_use_carries_the_exact_pseudocode_row`、`local_xrefs_list_code_uses_and_follow_back_to_the_decompiler`、`following_a_decompile_xref_into_another_function_stays_in_the_decompiler`、`x_on_an_unknown_identifier_reports_it_instead_of_opening_an_empty_window`、`a_decompile_xref_command_fills_the_xref_window`；界面说明见 `docs/DESIGN.md` §8.2；截图 `spike/gpui-pseudo-xref.png`（旧：按行字面量/行地址） |

### D. 视图选项

| # | 项 | egui 版 | gpui 版 | 验收方式 |
|---|---|---|---|---|
| D1 | 显示操作码字节列 | ✅ | ✅ | 列表默认**隐藏**字节列（与 IDA 一致），命令面板「显示/隐藏字节列」切换；测试 `palette_toggles_the_opcode_bytes_column`；截图 `spike/gpui-nobytes.png`（隐藏后只剩地址/助记符/操作数） |
| D2 | 浅色主题 | ✅ | ✅ | `theme.rs` 有 `DARK`/`LIGHT` 两套调色板（外壳 + 反汇编列表的底色/隔行/光标/选区/地址/字节/助记符/操作数/字面量/注释/标号），面板走访问器取色、切换即时生效并持久化；组件主题（dock/面板边框）也跟随 `Theme::change`；测试 `theme_toggle_switches_the_palette`；截图 `spike/gpui-light.png` |
| D3 | UI 缩放（`Ctrl+=` / `Ctrl+-` / `Ctrl+0`） | ✅ | ✅ | 新增 `src/metrics.rs`：线程内 `ui_scale`（0.75–2.0，步进 0.1）与 `px()` 包装，全部尺寸/字号改走它（10 个模块只换 import，约 260 处调用点不用改）；`Shell::render` 每帧发布当前值，`Ctrl+=`/`Ctrl+-`/`Ctrl+0` 与「视图」菜单三项都能改，写进 `gpui-state.json` 的 `zoom`；测试 `zoom_shortcuts_scale_the_shell`（菜单栏 34→37.4）、`view_menu_offers_zoom_controls`、`metrics::tests::scale_is_clamped_and_defaults_to_one`。边界：已保存的 dock 分栏宽度是像素值，不会随缩放比例重算 |
| D4 | 重置布局 | ✅ | ✅ | 菜单栏「重置布局」重建默认 dock 树并持久化；整窗测试 `reset_layout_keeps_every_pane`（点击后 dump 里 14 个面板名一个不少），截图 `spike/gpui-reset.png` |
| D5 | 面板聚焦快捷键（F2/F3/F6/F8/F9/F10、F5 伪代码、Tab） | ✅ | ✅ | Shell 根容器 `track_focus` + `on_key_down`，按键冒泡到根后调 `DockArea::select_panel(PanelId::from(entity_id))`；整窗测试 `pane_shortcuts_select_the_right_pane`（F9→Hex、F2→Functions、F5→Pseudo）。**Tab 已解决**：绑定到元素级上下文（`recraft-listing` → `TogglePseudo`、`recraft-pseudo` → `ToggleListing`），只在反汇编/伪代码里生效，文本框仍走焦点遍历；整窗测试 `tab_in_the_listing_opens_the_decompile_tab` 双向验证 |

### E. 会话与数据

| # | 项 | egui 版 | gpui 版 | 验收方式 |
|---|---|---|---|---|
| E1 | 外部改动重载（`data_version` 轮询） | ✅ | ✅ | 每 30 帧查一次 `PRAGMA data_version`，变化就重载列表/伪代码/hex 并写日志；测试 `external_writes_are_noticed`（两个连接，第二个提交改名后被检测到） |
| E2 | 字符串重建设置（最小长度） | ✅ | ✅ | 字符串面板底部：`最小长度 N  -  +  重建`；重建在后台线程用第二个连接跑 `extract_strings` + `persist_strings` + `set_string_min_len`，完成后刷新列表并写日志；截图 `spike/gpui-strings.png`。差别：egui 用 `DragValue` 直接输数字，这边是 ± 按钮 |
| E3 | 打开 / 关闭工程 | ✅ | ✅ | `Shell::load_project` 换掉 Workspace 实体、重新注册面板构造器、重建 pane 与默认布局；「打开工程…」走 `App::prompt_for_paths` 的原生选择器（oneshot 在 `cx.spawn` 里 await 后调 `load_project`），「关闭工程」回示例工作区。截图 `spike/gpui-open.png` 可见三个按钮。关闭路径有整窗测试 `closing_the_project_falls_back_to_the_demo_workspace`；打开路径的文件选择器未自动化 |
| E4 | 拖放打开工程 / 二进制 | ✅ | ✅ | gpui 根元素接 `ExternalPaths`：`on_drag_move` 画「松开以打开…」遮罩、`on_file_drop_exit` 撤掉、`on_drop` 把第一个路径交给 `Shell::import_source`（`.rcraft` 直接打开，其余先导入到同目录同名 `.rcraft`，已存在则直接打开，与选择器同一条分流）；测试 `dropping_a_project_opens_it_and_shows_the_hint` 模拟 `FileDropEvent::Entered/Submit`，断言遮罩出现、工程打开、落点后遮罩消失 |
| E5 | 重新分析（选项菜单，带取消） | ✅ | ✅ | 「选项」菜单末尾一项在空闲时是「重新分析」、运行中变成「取消分析」；任务在后台线程用第二个连接跑 `analyze_with_options` + `persist` + `apply_builtin`，状态栏显示「分析中… N.Ns」并在完成时刷新函数/名称/字符串/结构体/导航条/图；运行期间 shell 请求动画帧，结果无需等下一次输入；测试 `reanalysis_refreshes_the_function_list`、`analysis_without_a_project_asks_to_open_one` |
| E6 | 字符串编辑 / 隐藏 / 隐藏表头 | ✅ | ✅ | 行右键菜单「编辑 / 隐藏（文本覆盖后可恢复）」，编辑条预填原文、`Enter` 走 `Command::SetString` 写回、`Esc` 取消；页脚「☑ 隐藏表头」默认开启（HEADER 段是编译器元数据）；`read_strings` 合并 `string_override`（文本覆盖替换解码结果，隐藏行由 `Session::strings` 过滤）；测试 `editing_a_string_writes_it_back`、`hiding_a_string_removes_the_row_and_undo_brings_it_back`（均 `#[ignore]`，本地夹具）、`string_edit_bar_prefills_and_escape_cancels`、`strings_hide_header_toggle_filters_metadata_rows` |
| E7 | 标为字符串（`A` / MakeStrlit） | ✅ | ✅ | 反汇编裸 `A`、命令面板与右键菜单走同一路径：只对 `U` 后未定义字节新建 NUL 收尾的 ASCII C 串，无选区自动向后探测，多行选区以整段行给出显式范围（末尾含 NUL，或紧随其后的字节为 NUL）；命中可见串报已存在，命中隐藏串会恢复并保留文本覆盖；以代码/数据为目标或与任意已存串（含隐藏）重叠则拒绝。定义与 `Data` 分类同批，一次撤销/重做。UTF-16、Pascal/Delphi 等风格与 `Alt+A` 对话框不在 `A` 内；测试 `make_string_item_*`、`bare_a_marks_the_cursor_or_whole_selection`、`a_keeps_filtering_an_open_palette`、`marking_a_hidden_string_restores_the_row`（`#[ignore]` 本地夹具）、`marking_a_string_without_a_project_asks_to_open_one` |

### F. AI 与 MCP

| # | 项 | egui 版 | gpui 版 | 验收方式 |
|---|---|---|---|---|
| F1 | AI 设置对话框（模式/端点/模型/密钥/最大 token/系统提示词） | ✅ | ✅ | AI 面板工具栏「设置」、状态行或 选项 → AI 设置… 打开**独立窗口**（再次触发提升已开窗口；关闭丢弃草稿），聊天面板保持显示。DeepSeek / OpenCode Go / 自定义模式；预设端点只读 + 模型下拉，自定义可编辑端点/模型/密钥变量；密钥掩码、显示/隐藏、复制、清除（按 provider 身份记忆，切换不串 key）；最大 token；「系统提示词」区（中/英、软换行多行编辑、保存/恢复内置）。文本字段有光标、选区、剪贴板、撤销与 IME（`text_input.rs`）。逻辑在 `recraft-ai`（`ProviderMode`、`switch_mode`、`set_endpoint`、`clear_api_key`）；CLI 也读 `ai-settings.json`。测试 `ai_settings::tests::*`（3 项）、`options_menu_offers_ai_settings_and_the_window_opens_once`、`the_ai_pane_gear_and_status_line_ask_for_the_settings_window`、`text_input::tests::*`；截图 `.tmp/ai-settings-shot.png`（`RECRAFT_GPUI_AI_SETTINGS=1` + `RECRAFT_GPUI_AI_SETTINGS_SHOT=<png>`） |
| F2 | AI 多轮历史 | ✅ | 🟡 已实现、缺端到端验证 | 改成常驻 worker：一个线程持有 `Session` 与 `history`，问题经通道送入，连续提问会带上下文（`run_agent_with_history`）。本机无 provider 凭据，**未能做两问端到端验证**，只验证了编译与既有测试不回归 |
| F3 | MCP 面板 | ✅ | ✅ | 面板是**独立窗口**（菜单 MCP → MCP 服务器…，760×620、可缩放，居中于主窗口；再点菜单会提升已开的那扇，关窗口不停服务器，主窗口关闭时一并关闭）。面板按 egui 对齐：服务器（启停、端口、标准端口锁定、随 ReCraft 启动）、令牌（展示/复制/轮换，运行中换令牌提示重启）、写工具开关（下次启动生效）、OpenCode 配置（HTTP/stdio 二选一、条目与 `opencode mcp add` 命令的复制、`保存…` 写文件、端点提示）、工具清单（`recraft_mcp::catalog_localized`，随写工具开关增减；描述随界面语言显示中文译文，`tools/list` 仍为英文）。设置与令牌存 `gpui-state.json` 的 `mcp` 键；启动时按 `auto_start` 自启，accept 线程意外退出会回落到「服务器意外停止」，切换工程时面板状态与正在监听的服务器随新 `Workspace` 一起搬走（不停止监听）；早先布局里的 MCP dock 标签页变成「打开 MCP 窗口」入口。测试 `the_mcp_window_offers_the_server_entry_and_edits_its_settings`（含滚轮滚到条目区）、`the_mcp_window_opens_once_and_raises_the_same_window`、`switching_projects_carries_the_mcp_panel_state`、`mcp_settings_round_trip_and_an_old_file_still_loads`、`mcp::tests` 7 项；运行验证：持久化的自定义端口 8899 + 自动启动，`GET /health` 200、无令牌 `POST /mcp` 401、`tools/list` 18 个只读工具（无 `rename`）；截图 `spike/gpui-mcp-window.png` |

## 二、明确不做对齐的部分（记录理由）

- **窗口位置/大小记忆**：gpui 版已做（`gpui-state.json`），比 egui 的 `layout.json` 简单但够用。
- **拖动文件打开**：egui 早已实现（`handle_dropped_files`），gpui 于 2026-12-13 接入（E4）；
  此前"两侧都没有实现"的表述与代码不符，已纠正。
- **`CopyFocus` 约定**：gpui 标签不可选中，`Ctrl+C` 只归列表，无对应语义（ADR-016 S5 已记）。
- **字体安装（Consolas/Segoe UI 回退）**：gpui 用系统默认 + 显式 `font_family("Consolas")`，行为
  已一致；若出现缺字再处理。

## 三、已知与 egui 的表述差异（避免误读）

- egui 的「搜索」菜单其实是**面板导航**（跳到字符串/名称/导入/导出），不是文本搜索；
  IDA 的 `/` 是**编辑行尾注释**，不是搜索。之前口头对比里把这两条说反了，以此清单为准。
- 真正的「检索」能力在 egui 侧体现为各列表的 substring 过滤框（A1）。

## 四、切换判据

1. 上表 A–F 全部勾选，且每一项都有测试或截图证据（2026-12-13：A–F 全部 ✅，含 D3 缩放、D5 Tab）；
2. `cargo test --manifest-path crates/recraft-ui-gpui/Cargo.toml` 全绿（2026-12-13：92 passed / 9 ignored，
   9 项本地夹具单独跑 `-- --ignored` 全部通过）；
3. `scripts/smoke-ui.ps1`（当时的 `smoke-gpui.ps1`）通过（2026-12-13 release 帧 358,775 字节）；
4. 产品侧 `cargo build -p recraft-ui -p recraft-cli` 仍通过，`cargo test -p recraft-ui --bin recraft`
   198 passed（egui 冻结未破）；
5. 切换本身（默认 exe、打包载荷、README 主线、egui 归档）**另行取得用户同意**。

不在切换判据内、但仍与 egui 不同的项（记录以免误读为"完全一致"）：十六进制是只读文本转储而非
可选格子的网格、`Ctrl+C` 没有跨面板的 `CopyFocus` 约定、标签不能拖成应用内浮动窗口、反编译超长行
无横向滚动、AI 面板无「分析助手 / 结果」分组标题。这些属于后续体验项，不影响逆向主流程。

## 五、验收报告（2026-12-01）

### 5.1 证据索引

| 项 | 证据 |
|---|---|
| A1 列表过滤 | 测试 `list_filter_narrows_rows_and_clears`；截图 `spike/gpui-filter.png` |
| A2 面板导航菜单 | 测试 `view_menu_lists_the_panes_and_focuses_one`；截图 `spike/gpui-viewmenu.png` |
| A3 跳转 | 测试 `g_prefills_the_cursor_address_and_enter_raises_goto` |
| A4 xref 类型过滤 | 测试 `xref_kind_filter_narrows_the_rows` |
| B1 后退/前进 | 测试 `history_records_jumps_and_steps_both_ways`、`escape_raises_the_back_command` |
| B2 最近工程 | 测试 `recent_list_dedupes_and_caps`、`recent_menu_attaches_to_file_and_opens_its_project`、`project_passed_at_startup_enters_the_recent_list`、`failed_recent_project_keeps_the_current_session_and_is_removed` |
| C1/C2 改名/注释 | 测试 `ctrl_c_...`/`;`/`x` 系列与 `semicolon_opens_...` |
| C3 伪代码行尾注释 | 测试 `slash_opens_the_trailing_comment_bar_and_enter_emits_it`、`slash_prefills_the_stored_comment_and_enter_replaces_or_deletes_it`、`comments_shift_display_rows_but_folding_keeps_the_cursor_on_its_row`、`decompile_comment_written_from_the_pane_shows_and_undo_removes_it`；截图 `spike/gpui-pseudo.png` |
| C4 原型 | 测试 `y_requests_the_prototype_and_enter_writes_it_back` + 端到端（ignore） |
| C5 栈变量 | 测试 `var_tokens_parse_as_hex_offsets`、`v_opens_the_stack_variable_bar_and_enter_emits_it` |
| C6 撤销/重做 | 测试 `ctrl_z_and_ctrl_y_raise_undo_and_redo` + 端到端（ignore） |
| C7 数据定义 | 测试 `palette_marks_the_cursor_as_code_or_data`、`palette_defines_and_undefines_functions` |
| C8 结构体 | 测试 `struct_rows_flatten_structs_and_fields`、`struct_draft_validates_and_builds_fields`；截图 `spike/gpui-structform.png` |
| D1 字节列 | 测试 `palette_toggles_the_opcode_bytes_column`；截图 `spike/gpui-nobytes.png` |
| D2 浅色主题 | 测试 `theme_toggle_switches_the_palette`；截图 `spike/gpui-light.png` |
| D4 重置布局 | 测试 `reset_layout_keeps_every_pane`；截图 `spike/gpui-reset.png` |
| D5 面板快捷键 | 测试 `pane_shortcuts_select_the_right_pane`（F2/F5/F9） |
| E1 外部改动重载 | 测试 `external_writes_are_noticed`（ignore，本地通过） |
| E2 字符串设置 | 截图 `spike/gpui-strings.png` |
| E3 打开/关闭工程 | 测试 `closing_the_project_falls_back_to_the_demo_workspace`；截图 `spike/gpui-open.png` |
| F1 AI 设置 | 测试 `ai_settings::tests::the_settings_window_edits_the_provider_and_saves_the_key`、`custom_endpoint_edits_keep_each_key_with_its_own_endpoint`、`the_prompt_editor_saves_overrides_and_restores_the_builtin_prompt`、`options_menu_offers_ai_settings_and_the_window_opens_once`、`the_ai_pane_gear_and_status_line_ask_for_the_settings_window`、`text_input::tests::*`；截图 `.tmp/ai-settings-shot.png` / `.tmp/ai-settings-prompts-shot.png` |
| F3 MCP 面板 | 测试 `the_mcp_window_offers_the_server_entry_and_edits_its_settings`（含滚轮滚到条目区）、`the_mcp_window_opens_once_and_raises_the_same_window`、`switching_projects_carries_the_mcp_panel_state`、`mcp_settings_round_trip_and_an_old_file_still_loads`、`mcp::tests`；端口探测 True + 错误令牌 401 + `tools/list` 18 项（ADR-016 S8）；截图 `spike/gpui-mcp-window.png` |

`cargo test --manifest-path crates/recraft-ui-gpui/Cargo.toml`：**77 项通过、6 项本地夹具测试
`#[ignore]`**。

### 5.2 三处已知限制

1. **D3 UI 缩放（⛔）**：`Window::set_scale_factor` 仅测试构建可用，`set_rem_size` 只影响 rem，
   而界面尺寸全部是固定 `px()`。要做需把所有尺寸改为可缩放令牌，属独立重构。
2. **D5 的 Tab 切换（🟡，2026-12-13 已解决，见补充六）**：此前 gpui-kit 的全局 `AppTab` 先消费 Tab；
   现已用元素级 key context 局部覆盖，F2/F3/F5/F6/F8/F9/F10 不变。
3. **F2 多轮历史（🟡）**：常驻 worker 与 `history` 已实现，但本机无 provider 凭据，无法做
   「两问带上下文」的端到端验证。

### 5.3 切换默认 exe 的影响面（需用户同意后才执行）

- 改 `crates/recraft-ui-gpui` 的 bin 命名/打包脚本载荷（`scripts/package.ps1` 的 zip 与
  `packaging/inno/recraft.iss` 的安装列表里是哪个 exe），或把 egui 版改名归档；
- README 中英主线改为 gpui 版，预览章节改为"旧 egui 版"；
- 用户日常运行的 `target\debug\recraft.exe` 会变成 gpui 界面（当前 77 项测试覆盖，但仍缺 egui 的
  搜索、结构体字段编辑以外的若干细节）。
> 补充（2026-12-01）：D5 的 `Tab` 也试过 `cx.bind_keys` + 自定义 Action + `on_action`，测试断言"第一下 Tab 切到伪代码"**失败**，说明焦点遍历在绑定之前就消费了 Tab；实验代码与失败测试已回退。若要支持只能换键位（如 `Ctrl+Tab`），属交互决策。

> **结论调整（2026-12-01）**：本清单为**功能面**对齐，22 项已全部通过。把两版首开实机图并排看，表现层（地址空间导航条、函数列表四列、状态栏光标回显、xref 常驻标签等）仍有明显差距，已另立 [ADR-018](ADR-018-gpui-presentation-parity.md) 继续；切换默认 exe 的前提相应改为「ADR-017 全绿 且 ADR-018 的 P1–P3 完成」。

## 2026-12-06 补充：打开文件（导入可执行文件）

egui 的「打开」按扩展名分流：`.rcraft` 走 `Session::open`，其余走 `Session::create` 导入新工程
（工程落在 `<源文件名>.rcraft`，已存在则直接打开它）。

gpui 之前只有「打开工程…」，选到 exe/dll 会打开失败。现已对齐：

- 「文件 → 打开文件…（exe/dll/elf）」唤起文件对话框；
- 导入在后台线程执行 `Session::create`（读整个镜像可能很慢，不能卡 UI）；
- 成功后 `load_project` 打开新工程并写一条「导入 N 字节 → 路径」到输出面板，失败也写输出；
- 若同目录已存在同名 `.rcraft`，直接打开它而不是重新导入（与 egui 一致）。

测试：`import_lands_next_to_the_binary_and_leaves_projects_alone`（扩展名分流）、
`importing_a_binary_creates_a_project_that_opens`（用 `.tmp/newline.exe` 真导入再打开，断言有反汇编行）。

## 2026-12-06 补充（二）：欢迎页与文件对话框筛选

对照 egui 的欢迎页补齐两件事：

1. **未打开工程时的引导页**（`Pane::View` 在无会话时渲染 `welcome()`）：标题、拖放提示、
   「导入可执行文件…」「打开项目…」两个按钮、「最近打开」列表（最多 6 条，点击直接打开）、
   快捷键提示。面板拿不到 shell 句柄，所以按钮只写 `Workspace::pending_request`，
   由 `Shell::render` 每帧取走并调用对应的对话框/加载。
2. **文件对话框带筛选**：gpui 自带的 `prompt_for_paths` 没有扩展名过滤（`PathPromptOptions`
   只有 files/directories/multiple/prompt 四个字段），改用 `rfd`，与 egui 一致：
   - 打开文件：`可执行文件 (PE/ELF) (*.exe;*.dll;*.sys;*.elf;*.so;*.bin;*.out)` + `所有文件 (*.*)`
   - 打开工程：`ReCraft 工程 (*.rcraft)` + `所有文件 (*.*)`

截图：`spike/gpui-welcome.png`（无工程启动）。

## 2026-12-13 补充：拖放打开（E4）

- 纠正一条旧结论：本文件 §二 曾写"拖动文件打开：两侧都没有实现"。egui 的
  `handle_dropped_files` 一直有拖入覆盖层与扩展名分流，只是此前没进对齐清单。
- gpui 侧用框架自带的 `ExternalPaths` 拖放：根元素挂 `on_drag_move::<ExternalPaths>`（显示提示）、
  `on_file_drop_exit`（撤提示）、`on_drop::<ExternalPaths>`（取第一个路径）。提示是
  `drop-overlay` 整窗遮罩，样式对齐 egui 的拖入覆盖层。
- 打开与导入统一走 `Shell::import_source`：`.rcraft` 直接 `load_project`；PE/ELF 在后台
  `Session::create` 到同目录同名 `.rcraft`（已存在则直接打开，不重复导入），完成后写输出面板。
  选择器路径改为同一函数，两条入口不会再分叉。
- 验收：`dropping_a_project_opens_it_and_shows_the_hint`（`#[gpui_kit::test]`，用真实
  `.tmp/newline.exe` 建临时工程 → 模拟 `FileDropEvent::Entered`/`Submit` → 断言遮罩在、工程已打开、
  遮罩消失）；`cargo test --manifest-path crates/recraft-ui-gpui/Cargo.toml` 83 passed / 6 ignored。

## 2026-12-13 补充（二）：重新分析（E5）

- egui 的「选项 → 重新分析」带进度与取消；gpui 侧之前只在导入时自动分析，没有入口。
- 新增 `Workspace::start_analysis/cancel_analysis/poll_analysis`：后台线程用第二个连接跑
  `recraft_analysis::analyze_with_options`（`cancel: Some(AtomicBool)`）→ `persist` →
  `extract_strings` + `persist_strings` → `apply_builtin`，与 egui 的 `run_analysis_job` 同一套步骤。
- 结果落回 UI 线程后：清分析缓存、重读字符串行、重建函数/名称/结构体快照、重算导航条与 CFG，
  再 `reload` 当前窗口；若交叉引用面板开着则重跑查询。完成/取消/失败都写输出面板并带耗时。
- 「选项」菜单的同一槽位随状态切换「重新分析 / 取消分析」；状态栏左侧显示「分析中… N.Ns」，
  运行期间请求动画帧，所以结果不需要等下一次输入才出现。
- 验收：`reanalysis_refreshes_the_function_list`（真实临时工程，轮询到完成并断言函数表与日志）、
  `analysis_without_a_project_asks_to_open_one`（无工程只写提示，不启线程）；
  全套 `cargo test --manifest-path crates/recraft-ui-gpui/Cargo.toml`：85 passed / 6 ignored。

## 2026-12-13 补充（三）：字符串编辑与隐藏表头（E6）

- 行右键菜单（gpui-component 的 `ContextMenuExt`）提供「编辑 / 隐藏」，文本覆盖存在时多一项
  「恢复」；编辑条在字符串面板内，预填 `string_at` 的当前文本，`Enter` 执行
  `Command::SetString`（空文本 = 清除覆盖），`Esc` 取消。隐藏沿用同一命令的 `hidden: true`：
  `Session::strings` 会把它过滤掉，`Ctrl+Z` 可撤销恢复。
- `read_strings` 现在合并 `string_overrides`：文本覆盖替换解码结果，`overridden` 只在确有文本覆盖时
  为真（与 egui 的 `StringRow` 一致），所以「恢复」不会出现在只是隐藏的行上。
- 页脚新增「隐藏表头」开关（默认开），与 egui 的 `strings_hide_header` 默认值一致；HEADER 段行不再
  默认占列表。注意 egui 把该开关存在会话里、不持久化，这里同样不写盘。
- 验收：`string_edit_bar_prefills_and_escape_cancels`、`strings_hide_header_toggle_filters_metadata_rows`
  （UI）；`editing_a_string_writes_it_back`、`hiding_a_string_removes_the_row_and_undo_brings_it_back`
  （`#[ignore]`，复制 `.tmp/w3-notepad.rcraft` 到临时目录后真写回/撤销，避免污染夹具）。
  全套 87 passed / 8 ignored。

## 2026-12-13 补充（四）：标为字符串（E7）

- 命令面板（`Ctrl+P`）与列表右键菜单都多了一项「标为字符串（A）」，命令经 disasm 的
  `Command::MarkString` 交给 workspace 执行。
- `Workspace::mark_as_string` 与 egui 的 `create_string_item` 同一条规则：地址落在已有字符串内部则
  拒绝（不产生重叠条目）；已有条目只把 Hide 标记解除（替换文本保留）；没有条目时探测
  NUL 收尾的可打印 ASCII 段（IDA 的 `StrlitChars` 控制字符算正文），再发
  `DefineString` + `SetCodeData(Data)`，范围含终止符。
- 验收：`infer_ascii_string` 在真实工程上读出的长度与字符串行一致；
  `marking_a_hidden_string_restores_the_row`（隐藏后再 `A`，行、原文与 `overridden=false` 都回来）、
  `marking_a_string_without_a_project_asks_to_open_one`（只写提示）。
  全套 88 passed / 9 ignored（9 项本地夹具全部通过）。

## 2026-12-13 补充（五）：UI 缩放（D3）

- 之前判定"受架构限制"的理由仍然成立：`Window::set_scale_factor` 是 test-only，`set_rem_size`
  只影响 rem，而界面尺寸全是固定 `px()`。本轮改的是**尺寸入口**而不是逐个调用点：
  `src/metrics.rs` 提供 `px(v)` 包装（`v * ui_scale`）与线程内 `ui_scale`；
  `shell/panes/disasm/pseudo/graph/mcp_panel` 等模块只把 `use gpui_kit::px` 换成
  `use crate::metrics::px`，约 260 处调用点保持原样。
- `Shell::render` 每帧把 `self.zoom` 发布到线程内变量，所以一个窗口的缩放不会串到并行测试；
  默认 dock 布局在 `Shell::new_with` 里就要用恢复后的值，因此也提前发布一次。
- 快捷键与菜单：`Ctrl+=` / `Ctrl+-` / `Ctrl+0`（根元素在 ctrl 分支里处理，并 `stop_propagation`），
  「视图」菜单末尾三项；范围与 egui 一致 75%–200%、步进 10%，写入 `gpui-state.json` 的 `zoom`。
- 布局算式同步缩放：菜单栏 34 / 导航条 40 / 状态栏 24 的入账、下拉锚点的 padding/gap/宽度都乘
  `ui_scale`；菜单栏与状态栏加 `flex_none()`，缩放时不会被 dock 的最小高度挤扁（这是调试
  `zoom_shortcuts_scale_the_shell` 时发现的：34 px 的菜单栏一度被压到 24 px）。
- 已知边界：dock 的已保存分栏宽度是像素值，缩放后不会按比例重算；只影响侧栏/底栏的相对宽度，
  不影响可读性，记为后续可选项。
- 验收：`zoom_shortcuts_scale_the_shell`（`Ctrl+=` 后菜单栏 34→37.4 px、`Ctrl+0` 回 1.0）、
  `view_menu_offers_zoom_controls`、`metrics` 单元测试；全套 91 passed / 9 ignored。

## 2026-12-13 补充（六）：Tab 切换（D5 收尾）

- 之前失败的原因不是"绑定注册太晚"，而是 gpui-kit 的 `root_focus` 把 `Tab` 绑成了**全局**
  `AppTab`（context = `None`）。这次不抢全局键位，而是给两个元素各自的 key context：
  - 反汇编根元素 `key_context("recraft-listing")` + 绑定 `Tab → TogglePseudo`；
  - 伪代码根元素 `key_context("recraft-pseudo")` + 绑定 `Tab → ToggleListing`。
  两处都用 `cx.bind_keys(KeyBinding::new("tab", Action, Some(context)))` 注册；焦点在哪个上下文里，
  哪个绑定生效，其他位置（过滤框、字符串编辑条、AI 输入框）继续走 gpui 的 Tab 焦点遍历。
- Action 只做一件事：把 `Command::TogglePseudo` / `PseudoView::Command::FocusListing` 交给 workspace，
  workspace 设置 `focus_request`，shell 在下一帧 `focus_pane`（与现有 F 键同一条路径）。
- 验收：`tab_in_the_listing_opens_the_decompile_tab`——打开真实工程，点反汇编行 → `Tab` 选中
  「反编译」→ 点伪代码行 → `Tab` 回到「反汇编」；全套 92 passed / 9 ignored。

## 2026-12-13 补充（七）：Tab 的第二下回不去

- 实机现象：`Tab` 能从反汇编切到反编译，但**再按一下回不到反汇编**。原因是切面板只改了
  dock 的选中项，**键盘焦点仍留在刚被隐藏的反汇编视图上**；伪代码视图从未拿到焦点，它的
  `recraft-pseudo` 上下文和 `ToggleListing` 绑定自然不生效。之前的整窗测试在第二下 `Tab`
  前先点了一行伪代码，把这个缺口掩盖了。
- 修法：`Shell::focus_pane` 在 `select_panel` 之后调用 `PaneView::focus_content`，把焦点交给
  新显示的内层视图（反汇编/伪代码各自的 `focus` handle），等价于用户点进这个面板。现在
  反汇编 → `Tab` → 伪代码 → `Tab` → 反汇编，中间不需要再点一下。
- 验收：`tab_in_the_listing_opens_the_decompile_tab` 删掉了第二下 `Tab` 前的
  `window.click(("pseudo-row", 0))`，仍双向通过；实机用 PostMessage 连按两次 `Tab`，日志为
  `listing-action TogglePseudo` → `focus-pane Pseudo` → `pseudo-action ToggleListing` →
  `focus-pane View`。
- 已知边界（gpui-kit 侧，与按键绑定无关）：程序化 `select_panel` 切换后，**标签栏高亮**仍
  停在上一个标签（内容与焦点已经切对）；手动点标签、或再触发一次用户输入后会恢复。已记入
  ADR-018 的后续项，不在 D5 里用“重建整个 dock 布局”的代价去绕过（那会重置用户分栏）。

## 2026-12-13 补充（八）：反编译视图里的字符串交叉引用（C9）

- 实机现象：在「反编译」页把光标放到含字符串的行上按 `X`，没有任何反应；egui 版同一操作会
  打开 `xrefs to …`。原因是伪代码视图只绑了方向键、`/`、`V` 与 `Tab`，`X`/`Ctrl+J` 只在
  反汇编的 `recraft-listing` 上下文里有绑定。
- `PseudoView` 现在收下 `pseudocode_l2` 返回的 `literals`（引号文本 → 数据地址），并按 IDA/egui
  的规则解析当前行：`X` 先找行内第一个字面量，按表换成数据地址后发 `Command::XrefsTo`；
  找不到字面量就按该行地址查。`Ctrl+J` 发 `Command::XrefsFrom`，双击发 `Command::Follow`
  （有字面量跟到字符串数据，否则跟到该行地址）。交叉引用窗口画在反汇编上，所以 workspace
  打开窗口后同时把焦点请求指向「反汇编」页。
- 解析**不**用行地址去比对 xref：伪代码行是语句地址，可以晚于真正 `lea` 字符串的指令
  （notepad 的 `"Unknown exception"` 行是 `0x140002811`，加载它的 `lea` 在 `0x140002805`），
  egui 里的地址比对只是兜底，这里直接用字面量文本查表更稳。
- 验收：`x_on_a_string_literal_raises_xrefs_to_its_data`、`x_on_a_row_without_a_literal_asks_about_the_row`、
  `ctrl_j_raises_xrefs_from_the_row`、`double_clicking_a_string_follows_its_data`、
  `decompiled_string_rows_carry_the_literal_data_address`、`a_decompile_xref_command_fills_the_xref_window`；
  实机 PostMessage 在 notepad 的 `sub_140002800` 字符串行按 `X`，输出面板记
  `交叉引用 000000014002A7C0`，窗口列出 `0000000140002805 ↑ d`（截图 `spike/gpui-pseudo-xref.png`）。
## 2026-12-14 补充（九）：反汇编列表双击 / `Enter` 跟随操作数

- 实机现象：在反汇编里双击 `lea rcx, asc_1400183c0` 没有任何反应。原因是列表行只绑了左键
  `on_mouse_down` → `select(row)`，**整个视图没有双击分支**，键盘也没有 `Enter`；全仓库的
  `click_count >= 2` 只出现在交叉引用窗口行、伪代码行与 Strings 行。egui 版有这条
  （`follow_target`：解析操作数里第一个可映射的地址或符号），ADR-016 把它记成「已报未修」，
  但 S2/S3 一直没有落地。
- 修法：行的 `click_count >= 2` 与列表的 `Enter` 都发新命令 `Command::FollowOperand(cur)`。
  `DisasmView` 没有 session，由 `Workspace::follow_operand` 用 `operand_target`（`X` 用的同一套
  IDA 语义：直接/RIP 相对内存操作数已解析的绝对地址、`call`/`jmp` 的目标）解析后 `jump_to`。
  解析不到目标（寄存器移动、`ret`、数据行）时只在状态栏与日志写「无可跟随目标」，不往导航
  历史里塞空条目。列表页脚提示补成「双击/Enter 跟随」。
- 验收：`double_click_asks_to_follow_the_row_operand`、`enter_asks_to_follow_the_cursor_operand`
  （视图层发命令）、`following_a_lea_operand_opens_the_string_data`（本地 notepad 夹具：取第一条
  内存操作数指向存储字符串的指令，跟随后 `anchor` 落在该串地址、首行渲染为 `db '…'`；
  `#[ignore]`，CI 无夹具）。实测 `cargo test -p recraft-ui --bin recraft` 110 passed / 10 ignored，
  `-- --ignored` 10 passed。

## 2026-12-15 补充（十）：重新分析入口收尾

- 位置不变：仍在「选项」菜单末尾（IDA 的 `Reanalyze program` 在 Options → General… → Analysis，
  不在 File）；运行中同一槽位是「取消分析」。
- 没有打开工程时「选项 → 重新分析」灰显且不挂点击处理，不再点了以后只在输出面板提示
  「先打开一个工程」（对齐 IDA 未加载数据库时该命令不可用）。
- 状态栏左下角的分析指示器（`AU: 空闲` / `分析中…`）加了右键菜单：空闲时「重新分析」、运行中
  「取消分析」；没有工程时同样灰显。位置对齐 IDA 右键分析指示器重新分析程序。
- 验收：`reanalysis_is_only_enabled_once_a_project_is_open`、
  `options_menu_reanalysis_is_inert_without_a_project`、
  `status_bar_indicator_menu_is_disabled_without_a_project`、
  `status_bar_indicator_starts_reanalysis`；`cargo test -p recraft-ui` 118 passed / 11 ignored，
  `cargo build -p recraft-ui -p recraft-cli`、`cargo clippy -p recraft-ui --all-targets -- -D warnings` 通过。

## 2026-12-16 补充（十一）：`A` 的 IDA MakeStrlit 语义

- 调研 IDA 的 [MakeStrlit](https://docs.hex-rays.com/ida-actions/makestrlit) 后确认：`A` 不是“把任意
  字节改成字符串”的显示切换，而是把**当前未探索/未定义字节**建成当前字符串风格的项；代码、
  已定义数据或已有字符串要先 `U`。默认风格为 NUL 收尾的 ASCII，允许字符来自 `StrlitChars`；
  有锚点/选区时选区决定范围，完成后锚点抬起；命令同时生成自动名称。Unicode 是另一种字符串
  风格（`Alt+A` 对话框或单独的 Unicode 热键），不是 `A` 的自动识别分支；Pascal/Delphi 与
  `Array` 改长度也不属于 `A`。
- 反汇编列表现在真正绑定裸 `A`（无 `Ctrl/Alt/Shift`）：存在命令面板、输入条或交叉引用窗口时
  键归当前层；无覆盖层时单行发 `MarkString { start: 光标/选区首行, last: 多行选区末行 | None }`。
  命令面板索引 16 与右键“标为字符串”仍复用同一命令，只发单行范围。
- `Session::make_string_item` 收拢之前散在 UI 的探测、重叠与批次逻辑，返回
  `MakeStringOutcome`（创建、恢复、已存在、非未定义、重叠、无合法 NUL 结尾）。新串的正文与
  终止符必须全是 `CodeData::Undefined`；选区结尾含 NUL，或 NUL 紧跟选区正文。全量检索 `string`
  表（不经过隐藏过滤）防止与可见或 `U` 隐藏的旧串重叠。成功时 `DefineString`/`SetString` 与
  `SetCodeData(Data)` 同批，失败不改库也不留空撤销项；无多行选区时仍自动探测到 NUL。
- 边界：ReCraft 的字符串模型只有 NUL 收尾的 ASCII/UTF-16LE C 串，因此选区没有可用 NUL
  就拒绝，不伪造终止字节；Hex 窗格目前只是被动文本视图，不在本次 `A` 的作用范围内。
- 验收：core 的 `make_string_item_scans_undefined_text_and_shares_one_undo_batch`、
  `make_string_item_selection_needs_an_undefined_nul_boundary`、
  `make_string_item_restores_hidden_strings_and_refuses_overlap`、
  `make_string_item_refuses_non_strings_without_editing`；UI 的
  `bare_a_marks_the_cursor_or_whole_selection`、`a_keeps_filtering_an_open_palette` 及原隐藏恢复/
  无工程测试。

## 2026-12-23 补充（十二）：反编译视图的 `X` 按光标下符号查交叉引用（C9）

- 实机现象：在反编译页点击 `v1`、函数名或全局量后按 `X`，没有像 IDA / 旧 egui 版那样列出
  该名字的引用。GPUI 迁移后的 `PseudoView` 只保留「当前行第一个字面量，否则行地址」两条路径，
  `XrefOrigin::Decompile` 只用来拼标题；局部变量使用行、按名字解析、跟随回反编译视图都丢了。
- 现在 `X` 先取文本光标下的 token（点击产生的折叠光标，或选区头；紧挨 token 末尾的边界也算），
  依次解析：字符串字面量（按 `literals` 表换成数据地址）→ 局部变量（签名参数、声明块里的
  `v1`/`var_XX`/改名后的栈变量，列出本函数用到它的行）→ 自动名（`sub_…`/`qword_…` 等 17 种
  前缀）或 `0x…` 地址 → 交给会话名字表解析的普通标识符。空白、标点、关键字、类型、寄存器
  保持旧的行地址回退；不在映射段里的地址、结构体字段和会话不认识的标识符只在状态栏提示
  「`<名字>` 没有交叉引用」，不弹空窗口。纯键盘行游标没有文本光标时按行内字面量、局部变量、
  自动名或地址的顺序取第一个，和 `N` 的行游标习惯一致。
- 局部变量的引用窗口不查 `xref` 表：`PseudoView::local_xrefs` 遍历本函数行，用已有的变量
  词法规则跳过字符串/注释/成员访问，按 IDA 类型字母给出 `define`（声明行）、`write`（首个
  赋值运算符在名字后，含 `+=`/`++`）、`offset`（前面是 `&`）、`read`（其余）；方向箭头相对
  按 `X` 时的语句地址。操作数展示伪代码行文本，不再显示指令。
- 跟随规则恢复 egui 版：`Command::Follow`（代码/数据目标）先看 `xrefs_query.origin`，为
  `Decompile` 时调用 `follow_decompiled`：目标在函数内就切回/停在反编译页并选覆盖该地址的
  语句（`select_address` 精确命中优先，否则取地址不大于目标的最后一行），折叠块或折叠的声明
  块会展开；跨函数经 `jump_to` 切到所属函数并压历史；数据目标没有伪代码行，退回反汇编。
  局部变量使用行另有 `Command::FollowPseudoRow { addr, row }`：声明块多行与签名共用函数起始
  地址，必须带行号才能落到被点到的那一行，`PseudoView::select_row` 还会校验该行地址未过期。
- 验收：`pseudo::tests::x_reflects_the_identifier_under_the_caret`（`v2 = (uint32)v1;` 的
  两个局部量、类型/关键字回退、函数名、参数、末尾边界）、`clicking_a_local_then_x_queries_that_local`
  （真实点击 `v1` 后按 `X`）、`x_resolves_globals_addresses_literals_and_unknown_fields`、
  `local_xrefs_mark_definition_writes_reads_and_address_taking`（含 `+=`/`++`/`==`/`&v`/
  字符串与注释排除）、`select_address_covers_a_statement_and_expands_a_folded_block`、
  `disasm::tests::xref_follow_on_a_local_use_carries_the_exact_pseudocode_row`、
  `workspace::tests::local_xrefs_list_code_uses_and_follow_back_to_the_decompiler`（真实 notepad
  夹具：`var_30` 的声明 + `&var_30`，跟随回声明行）、
  `following_a_decompile_xref_into_another_function_stays_in_the_decompiler`（跨函数仍停在
  反编译并选覆盖调用点的语句；数据退回反汇编）、
  `x_on_an_unknown_identifier_reports_it_instead_of_opening_an_empty_window`。

## 2026-12-23 补充（十三）：反编译页按 `X` 不再切到反汇编页

- 实机现象：在反编译窗口按 `X`，交叉引用窗口虽然出来了，但主区被切到反汇编页签。原因是
  浮窗只画在 `DisasmView` 上，`open_pseudo_xrefs` / 反编译 `Ctrl+J` 只能把
  `focus_request` 指向 `Pane::View` 让浮窗可见；这不是 IDA 的行为（伪代码窗口保持在前，
  `xrefs to …` 浮窗压在它上面）。
- 修法：`PseudoView` 现在也有同一份 `XrefView` 状态，并渲染同样的四列浮窗
  （`pseudo_xref_panel`：方向/类型/地址/文本、当前引用 `▶`、空表提示、底部行号提示与
  `×` 关闭）。窗口打开期间由它接管按键：↑↓/Home/End 只移动窗内光标，Enter/双击按当前行
  发 `Command::FollowXrefRow { addr, row }`（局部变量行）或 `Command::XrefFollow(addr)`
  （代码/数据目标），`Ctrl+C` 用 `disasm::xref_row_text` 复制制表符四列，Esc/× 关闭；
  下面的伪代码行光标、变量高亮与文本选区不动。`PseudoView::replace` 会清掉旧浮窗，避免
  换函数/重新分析后残留。
- 路由：`Workspace::show_xrefs` 按 `XrefRequest.origin` 把浮窗交给对应视图——
  `Decompile` 清掉反汇编浮窗并调用 `PseudoView::show_xrefs`，同时让 `focus_request`
  指向 `Pane::Pseudo`；`Listing` 反向清掉反编译浮窗，浮窗仍画在反汇编页。`open_pseudo_xrefs`
  与反编译 `Ctrl+J` 改请求 `Pane::Pseudo`；新的 `pseudo::Command::XrefFollow` /
  `FollowXrefRow` 直接走已有的 `follow_decompiled` / `follow_decompiled_row`（代码引用留在
  反编译，数据回退反汇编）。`Xrefs` 镜像页签的 `workspace.xrefs` 不变。
- 验收：`pseudo::tests::xref_window_over_pseudocode_owns_keys_and_follows_its_row`
  （四列布局、窗口打开时 ↑ 不动伪代码行光标、↓ 只移窗内光标、Ctrl+C 复制四列、Enter
  发 FollowXrefRow、无行号的 XrefFollow、Esc 不产生命令）、
  `xref_window_over_pseudocode_click_selects_and_double_click_follows`（点击只选窗内行、
  双击跟随）、`workspace::tests::a_decompile_xref_command_fills_the_xref_window`
  （`focus_request == Pseudo`、伪代码视图有浮窗且反汇编没有）、
  `local_xrefs_list_code_uses_and_follow_back_to_the_decompiler` 与
  `following_a_decompile_xref_into_another_function_stays_in_the_decompiler`（改走伪代码浮窗
  命令后仍正确跟随）、`x_on_an_unknown_identifier_reports_it_instead_of_opening_an_empty_window`；
  完整 `cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`、
  `cargo build -p recraft-ui -p recraft-cli` 与 `scripts/smoke-ui.ps1`（debug 二进制 +
  notepad 夹具）通过。
