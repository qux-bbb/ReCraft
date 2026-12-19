# ADR-018 gpui 表现层对齐（第二轮）

- 状态：**已完成**（2026-12-14 egui 退役，见 [ADR-019](ADR-019-retire-egui.md)）
- 日期：2026-12-01
- 关联：ADR-016（gpui 迁移）、ADR-017（功能面对齐）

## 背景

ADR-017 是按「关键词逐条对齐」做的功能清单，22 项已全部通过。但把两版首开实机图并排看，差距仍然
明显——差的是**信息密度与版面构成**，不是功能有没有：

- egui 首开：`spike/egui-open.png`（1936×1048，最大化）
- gpui 首开：`spike/gpui-open-default.png`（1400×900，默认渲染尺寸）

窗口尺寸不同，比例会有视觉干扰；判定差异时以「部件是否存在、列是否有信息」为准，不以像素位置为准。

本 ADR 记录第二轮：表现层（版面、列、状态反馈）的对齐项。功能项仍以 ADR-017 为准。

## 一、差异清单

| 编号 | 项目 | egui 行为 | gpui 现状 | 验收方式 |
|---|---|---|---|---|
| P1 | 地址空间导航条 + 图例 | 彩色长条按段/分类着色 + 五色图例（`app.rs` 的 navigation band + legend） | ✅ 菜单栏下方常驻一条 12px 导航条 + 五色图例：段按权限着色（可执行=指令、可读=数据、其余=未探索），上半条按函数范围叠加常函数色，导入 IAT 画竖线；数据来自 `nav_model(session, functions, imports)`。测试 `navigation_band_covers_the_segments_and_functions`（段/函数非空、位置映射 0..=1、跨度不越界）；截图 `spike/gpui-navband.png` | 截图 + 模型测试 |
| P2 | 函数列表四列 | 函数名 / 段 / 偏移 / 长度，底部「行 N / 总数」 | ✅ 「名字 · 段+偏移 · 长度」三组四值（不显示地址列，与 IDA 一致）；过滤条右侧显示计数「共 N 条」/「M / N 条」。测试 `function_rows_carry_segment_offset_and_length`、`list_count_reports_shown_and_total`；截图 `spike/gpui-columns.png`、`spike/gpui-count.png`。差别：egui 在列表底部显示「行 N / 总数」，这里放在过滤条且不含光标行号 | 截图 + 行文本断言 |
| P3 | 状态栏光标回显 | 右侧「地址: 字节 start.」+「（与十六进制视图同步）」；左侧「AU: 空闲」状态位 | ✅ 右侧显示「光标地址: 指令 · 与十六进制视图同步」，随光标移动刷新，指令按词边界截断；测试 `status_bar_mirrors_the_listing_cursor`；截图 `spike/gpui-status-final.png`。**根因已定位并修复**：dock 的面板是延迟绘制（deferred），会越过祖先的裁剪画到状态栏上；把 dock 容器改成显式高度（`viewport - 菜单栏 34 - 导航条 40 - 状态栏 24`）后不再重叠 | 截图 + 状态文本随光标变化的测试 |
| P4 | xref 常驻标签 | 「交叉」作为主区标签，随时可切回 | ✅ 新增 `Pane::Xrefs`（「交叉引用」标签，位于主区第 3 个），镜像 `show_xrefs` 的结果，行可点击跳转；测试 `xrefs_pane_mirrors_the_last_xref_query`（真实工程：查询后行数 > 0、面板读到同一批行、标题含「交叉引用」）；截图 `spike/gpui-xrefs-pane.png`（标签在，空态文案）。弹窗 `X`/`Ctrl+J` 保留 | 截图 + 测试 |
| P5 | AI 面板操作项 | 「分析」按钮、「新对话」、「附带选中内容」勾选 | ✅ 「分析」用内置问题提问、「新对话」清空对话并重建 worker（history 归零）、「☑/☐ 附带选中内容」把光标行作为前缀；测试 `ai_prompt_prefixes_the_attached_selection`；截图 `spike/gpui-ai-toolbar.png` | 截图 + 点击后状态变化 |
| P6 | 菜单项数量与可用性 | 文件 / 编辑 / 跳转 / 搜索 / 视图 / 选项 / 窗口 / MCP / 帮助（9 项，多数有子项） | ✅ 9 项菜单全部可点开且有可执行条目：文件（打开/关闭/最近）、编辑（撤销/重做/重命名/注释）、跳转（跳转地址/交叉引用/引用出去/后退/前进）、搜索（函数/字符串/名称）、视图（13 个面板）、选项（主题/字节列）、窗口（重置布局）、MCP（服务器…/启动/停止）、帮助（关于）；测试 `menu_bar_opens_and_every_menu_has_items`、`xrefs_sit_in_the_jump_menu_and_help_keeps_only_about`、`the_jump_menu_xrefs_items_query_the_cursor_address`；截图 `spike/gpui-menubar.png` | 截图 + 点击展开测试 |
| P7 | 标签可关闭 | 每个标签带 × | 未验证（本 ADR 不含） | 待定 |

P7 先不列入本轮范围：需要先确认 gpui-kit dock 是否支持关闭标签，未验证前不写实现。

## 二、执行顺序

1. **P2 函数列表四列**：数据来自会话（函数地址 + 段 + 长度），改动集中在 `Workspace::functions` 快照与
   函数面板渲染，风险最低；
2. **P1 导航条**：需要按段汇总分类字节数（函数体、数据、未探索、外部符号），先确认 `Session` 能拿到
   什么，再决定是照 egui 逐段着色还是先做「比例条 + 图例」；
3. **P3 状态栏**：把光标地址、当前指令文本、十六进制同步提示接进状态栏；
4. **P4 / P5 / P6**：依赖面板与菜单改造，放在最后。

## 三、与原目标的关系

ADR-017 的结论调整为：**功能面已对齐；表现层按本 ADR 继续补**。切换默认 exe 的前提相应改为：
ADR-017 全绿 **且** ADR-018 的 P1–P3 完成（P4–P6 可作为后续版本内容）。

## 四、第二轮补充项

| 编号 | 项目 | egui 行为 | gpui 现状 | 验收 |
|---|---|---|---|---|
| P7 | 主区标签构成 | 反汇编 / 反编译 / 交叉 / 十六进制 / 字符串 / 本地类型 / 导入 / 导出（8 个平铺） | ✅ 主区标签改为 反汇编 / 伪代码 / 交叉引用 / 十六进制 / 字符串 / 结构体 / 导入 / 导出 / 图形概览；左栏只留 函数 与 名称/段，右栏只留 AI，底部 输出；MCP 面板改为独立窗口（菜单 MCP → MCP 服务器…，见 ADR-017 F3）。截图 `spike/gpui-close.png`，测试 `reset_layout_keeps_every_pane` 仍通过 | 截图 |
| P8 | 标签可关闭 | 每个标签带 × | ✅ **标签上的 × 已显示**（根因是没注册图标资源，见追记六）：`Cargo.toml` 开 `gpui-kit` 的 `assets` feature，`main.rs` 里 `application().with_assets(gpui_kit::assets::Assets)`；面板内临时 × 已移除。测试 `closing_a_pane_removes_it_and_focus_brings_it_back`；截图 `spike/gpui-tabs-final.png` | 截图 + 测试 |

### 2026-12-05 追记：`select_panel` / `remove_panel` 实际无效

在给「关闭当前面板」写测试时发现一个更严重的问题：**`focus_pane()` 从来没有真正切换过标签**。

- 证据：`focusing_a_pane_changes_the_active_tab` 断言调用 `focus_pane(Pane::Hex)` 后 `DockArea::dump()`
  里的 `active_index` 变化，**失败**——dump 始终是 `active_index: 0`；
- 反证：同一测试基座里用 `set_center(DockLayout::tabs().panel(view).panel(hex).active_index(1))`
  重建布局，`active_index` 能正确变成 1（测试 `active_index_survives_set_center` 通过）；
- 结论：`DockArea::select_panel(PanelId::from(entity_id))` 与 `remove_panel(...)` 都返回得太早——
  `placement_of_panel` 找不到该 id。用 `entity_id` 构造 id 与 `DockLayout::panel()` 内部使用的构造方式
  一致，但实际树里的 id 对不上，具体来源尚未查清。

影响：A2（视图菜单聚焦）与 D5（F 键聚焦）此前只验证了 `last_focused` 字段，**不能算真正可用**；
「关闭当前面板」同理。两处状态改为 🟡，待修复。

### 2026-12-05 追记（二）：根因已定位并修复

上面那条"id 对不上、来源未查清"的结论，下一步就查清了：**`register_panel` 的构造闭包里新建了实体**。

```rust
// 修复前：每次 DockArea::load 都造一个新的 PaneView
register_panel(cx, name, move |_ctx, _window, cx| {
    let entity = cx.new(|cx| PaneView::new(pane, ws.clone(), cx));
    panel_handle(entity)
});
```

`DockArea::load` 会按面板名重建面板，于是恢复存档后树里是新实体，而 `Shell::panes` 还持有旧实体——
`PanelId`（就是 EntityId 的 u64）自然对不上，`select_panel` / `remove_panel` 在
`placement_of_panel` 就返回了。

修法：先把所有面板实体建好，注册闭包只返回既有实体：

```rust
let entity = existing.iter().find(|(other, _)| *other == pane).map(..).expect(..);
register_panel(cx, name, move |_ctx, _window, _cx| panel_handle(entity.clone()));
```

另外发现测试之间会通过真实 `gpui-state.json` 互相污染（并行测试读到别人写的 dock 树），已让
`persist::load/save` 在 `cfg!(test)` 下默认不读写真实配置。

结果：`focusing_a_pane_changes_the_active_tab`（dump 的 `active_index` 变化）与
`closing_a_pane_removes_it_and_focus_brings_it_back`（关闭后标签消失、再聚焦回来）都通过；
A2 / D5 / P8 相应转 ✅。

### 2026-12-05 追记（三）：标签 × 的验证结果

按要求做了验证，结论**互相矛盾**，如实记录：

- 上游实现（`gpui-component/src/dock/tab_panel.rs`）里 × 的显示条件是
  `!collapsed && skin.close_button_visible && group.is_panel_closable(..)`，**与悬停无关**，
  不是 hover-only；
- 我们的测试 `tabs_draw_a_close_button` 用 `debug_selector("dock-tab-close-button")` 查到了按钮：
  `Bounds { origin: (1701, 40), size: 20×20 }`，视口 1920×1080——说明按钮**被画出来了**；
- 但应用截图（1400 与 1920 两档、深色浅色都试过）里**看不到 ×**。

可能的差异：上游测试用 `panel_view(panel_handle(..))` 包装后安装，我们用 `DockLayout::panel(entity)`
直接装；`Tab::suffix` 也许在 raw panel 路径下被布局裁剪。下一步用带背景色的调试 suffix 或打印
`group.is_panel_closable` 的实际返回值来定位。

现状：关闭能力已由「窗口 → 关闭当前面板」提供且可测（见上一条追记），× 的显示问题不影响功能。

### 2026-12-05 追记（四）：`panel_view` 安装方式无效

按计划试了第 1 条：把默认布局里的 `.panel(entity)` 全部换成
`.panel_view(panel_handle(entity.clone()), cx)`（上游测试用的就是这种装法）。

结果：**截图与改动前逐字节相同**（`spike/gpui-close-x2.png` 与 `gpui-close-x.png` 同哈希），
标签上仍然没有 ×。47 项测试仍全绿，说明这只是外观差异、不是功能回归。

因此第 2 条（给 suffix 加亮色背景判断"裁剪还是没渲染"）做不了——`Tab` 的 suffix 在
`gpui-component` 里，改依赖不在本仓库范围内。结论：

- **× 的显示问题不解决**，关闭能力由「窗口 → 关闭当前面板」提供（有测试覆盖）；
- 这个实验改动已回退，代码保持原状；
- 若将来要追，应向 gpui-component 报 issue，或在 fork 里给 `Tab::suffix` 加 `debug_selector`/背景色。

### 2026-12-05 追记（五）：改为面板内 ×

上游 tab 的 × 显示不了，于是按「B 方案」在**每个面板右上角**画一个 18×18 的 ×，走我们自己的关闭链路：

```
PaneView 里点 × → Workspace::request_close(key) → Shell::render 每帧取走 pending_close
                → Shell::close_pane(kind) → DockArea::remove_panel
```

- `Pending_close` 存在 `Workspace`，因为面板拿不到 `Shell` 句柄；
- 关闭后 `Shell.closed` 记录该面板，从「视图」菜单再次选中会自动加回（`reopen_pane`）；
- 截图 `spike/gpui-panel-close.png` 里能看到反汇编 / 输出 / AI 助手三个面板右上角的 ×。

踩到的一个测试坑：gpui-kit 的 `window.click(id)` 对我们的绝对定位 × 命中失败（hit-test 报 ID 不匹配），
所以测试改为直接触发 `request_close`，而不是模拟点击；点击路径在真机截图上确认可见可用。

### 2026-12-06 追记（六）：× 的真正根因是没注册图标资源

用户问「这是 gpui-component 的 bug 吗」，继续查发现不是：

- dock 的 × 是 `Icon::new(IconName::Close)`，一个 **SVG 图标**；
- gpui 里 SVG 依赖注册的 `AssetSource`（`gpui-kit-assets` 的文档写明了
  `application().with_assets(Assets)`）；
- 我们的 `main.rs` 只有 `application().run(...)`，且 `gpui-kit` 只开了 `test-support`，
  `assets` feature 都没开——所以**所有图标都画成了空白**，× 只是最容易注意到的一个。

修法两行：

```toml
gpui-kit = { version = "=0.11.0", features = ["test-support", "assets"] }
```

```rust
application().with_assets(gpui_kit::assets::Assets).run(|cx| { ... })
```

结果：标签上直接出现 ×（截图 `spike/gpui-tabs-final.png`），顺带菜单/工具栏的图标也有了；
方案 B 的面板内 × 与它的 `pending_close` 通道已移除，关闭统一走 dock 的 ×。
`closing_a_pane_removes_it_and_focus_brings_it_back` 仍覆盖「关闭 + 视图菜单加回」。

### 2026-12-06 追记（七）：按 egui 实机对齐第一轮

对照 1920 宽、浅色、同一工程的两张实机图（`spike/cmp-egui.png`、`spike/cmp-gpui2.png`），这轮改了四处：

1. **删掉顶部工具条**（最近 / 主题 / 重置布局 / 关闭工程 / 打开工程… / EN）——egui 全放在菜单里；
   语言切换移到「选项 → 切换语言 中/EN」，其余动作菜单里本来就有；
2. **标签改名**：伪代码 → 反编译、交叉引用 → 交叉、结构体 → 本地类型，与 egui 一致；
3. **左栏只留「函数」**（占满左栏），名称/段不再默认显示，仍可从「视图」菜单打开；
4. 测试同步改为走菜单（`("menu", i)` + `("menu-item", j)`），并把 reset 测试的面板清单改成显式列表。

仍与 egui 不同（下一轮）：

- 主区末尾还有「图形概览」标签（egui 没有），应移出默认布局；
- 函数面板缺列头（函数名 / 段 / 偏移 / 长度）与底部「行 N / 总数」；
- 状态栏文案：egui 是「AU: 空闲 | 已加载 …」+「地址: 字节 指令 （与十六进制视图同步）」；
- AI 面板缺「分析助手 / 结果」两个分组标题。

### 2026-12-06 追记（八）：函数面板列头与行计数、图形概览移出

- **图形概览**不再进默认标签条（egui 没有这个标签）；面板仍注册，可从「视图」菜单打开；
- **函数面板**改为 IDA/egui 的列式布局：列头「函数名 / 段 / 偏移 / 长度」、四列对齐的行、
  底部「行 N / 506」。行文本仍是 `name seg+off len`（`workspace.functions` 不动，其它地方照用），
  显示时 `split_function_row` 拆成四列；点击行设置 `Workspace::function_cursor`，底部计数随它走。

截图：`spike/gpui-functions.png`。

### 2026-12-06 追记（九）：点击函数行的延迟来自每页 4000 行

点函数行要等一会儿才有反应。逐段计时（debug 构建）：

| 步骤 | 4000 行/页 | 400 行/页 |
|---|---|---|
| `load_page` | 148–181 ms | 12–26 ms |
| `hex_rows` | <1 ms | <1 ms |
| `pseudo_for` | 7–17 ms | 7–17 ms |
| `graph_for` | <1 ms | <1 ms |
| **`jump_to` 合计** | **145–168 ms** | **22–38 ms** |

egui 的 `DISASM_ROWS` 是 400，我们设成了 4000（十倍工作量）。改成 400 后单次跳转降到
约 30 ms；列表到底部时仍由 `want_more` → `Workspace::extend` 追加下一页。

### 2026-12-06 追记（十）：点击函数行的响应感

400 行/页之后单次 `jump_to` 仍是 22–33 ms（真实窗口实测，`RECRAFT_GPUI_BENCH_JUMP=1` 可复现），
其中反编译 7–17 ms、取行 12–26 ms。两处改进：

1. **先画高亮再取页**：点击只设置 `function_cursor` 并 `notify`，取页放到**两帧之后**
   （`on_next_frame` 回调在帧首执行，一次跳转仍会挡住高亮那一帧；两次跳转才能先让高亮出画）。
2. **反编译/CFG 缓存**：`analysis_cache: HashMap<u64, (Rows, String, GraphData)>`，上限 32 个地址，
   命中时省掉 7–17 ms。

实测（debug，真实窗口）：

| 场景 | 耗时 |
|---|---|
| 首次跳转（未缓存） | 20–32 ms |
| 再次跳转（命中缓存） | 14–17 ms |

自测命令：`$env:RECRAFT_GPUI_BENCH_JUMP=1` + exe 带工程启动，stderr 会打印每个地址冷/热两次耗时。

### 2026-12-06 追记（十一）：点击延迟的最终结论

用 `RECRAFT_GPUI_FRAME_LOG=1` 采到一次真实会话（2231 个帧间隔、9 次点击）：

| 指标 | 数值 |
|---|---|
| 常规帧间隔 | 平均 17.1 ms，p95 19.4 ms |
| 点击后的那一帧 | 21–36 ms（比常规多 5–20 ms，即 `jump_to` 的开销） |
| 最大间隔 | 228 ms（仅启动首帧） |

**没有发现异常**：点击到界面响应就是"一帧"，没有掉帧、没有等待输入才刷新的情况。
上一版"延后两帧"才是真正的卡顿来源，已回退（见追记十的补丁 `015dbed`）。

若还要更快，只剩一招：把反编译改成按需计算（切到「反编译」标签时才算），可再省 7–17 ms；
属于功能改动，暂不做。诊断开关保留：`RECRAFT_GPUI_FRAME_LOG` / `RECRAFT_GPUI_BENCH_JUMP`。

### 2026-12-07 追记（十二）：应用图标对齐 egui

egui 用 `assets/recraft.ico` + `assets/recraft-64.rgba` 设置窗口图标并在 About 里显示。
gpui 的 `WindowOptions` **没有图标字段**，也没有设置窗口图标的 API，所以分两步补：

1. **exe 资源图标**（`build.rs`）：把 `assets/recraft.ico` 通过 `embed-resource` 编进 exe
   （`1 ICON DISCARDABLE "…/recraft.ico"`，.rc 在 OUT_DIR 生成，路径用绝对路径）。Windows 的
   资源管理器、任务栏、Alt-Tab 在没有窗口图标时回落到 exe 图标，所以这一步就把任务栏图标补上了。
   验证：`[System.Drawing.Icon]::ExtractAssociatedIcon(exe)` 取出 32×32 的 ReCraft 图标（`spike/gpui-exe-icon.png`）。
2. **About 卡片**（帮助 → 关于）：`Shell::about_open` + `about_card()`，居中卡片里放 64×64 图标
   （`include_bytes!("assets/recraft.png")` → `Image::from_bytes(Png)`）、名称、版本、许可证与说明，
   背后是 45% 黑遮罩，右下「关闭」。截图：`spike/gpui-about2.png`。截图钩子：`RECRAFT_GPUI_ABOUT=1`。

未做（用户未选）：函数列表每行的 `ƒ`、AI 面板的 `»`。（2026-12-19 追记：AI 面板的设置入口已按 egui 语义恢复——工具栏「设置」与 选项 → AI 设置… 打开独立设置窗口；`»` 折叠按钮仍不做。）

### 2026-12-07 追记（十三）：反编译视图的行号与语法高亮

gpui 版的「反编译」原本是「16 个十六进制字符的地址列 + 单色文本」，既不像 IDA 的伪代码窗口，也不像
egui 的 `pseudo_view`（那边早就是行号槽 + `append_pseudo_line` 的 C 语法着色）。这一轮按 egui 的成品对齐：

1. **行号槽**：每行左侧是 1 起的行号，右对齐、暗色（`Listing::line_number`）、整段等宽（按总行数
   位数取宽，至少两位），取代原来的地址列；地址改挂到行号槽的 tooltip 上，不再占正文宽度。
2. **语法高亮**：新增 `src/syntax.rs`，把一行伪代码切成 `Keyword` / `Type` / `Register` / `Name` /
   `Number` / `String` / `Comment` 七类 token（关键字与类型同色，字符串与注释同色，与 egui 一致）。
   行文本用 `StyledText::with_highlights` 按 token 范围上色，仍是**一段文本**排版，所以字符宽度、
   空格与对齐不受影响。深/浅两套 `Listing` 各补了 `line_number` / `number` / `register` / `name`
   四色（取值对齐 egui 的 `Palette`）。
3. **行游标可见**：当前行整行铺 `Listing::cursor_bg`（之前有游标却画不出来），其余行悬停铺
   `Listing::alt`；点击某行把游标移过去，`↑`/`↓`/`PgUp`/`PgDn`/`Home`/`End` 移动后列表会自动滚到
   该行（`UniformListScrollHandle::scroll_to_item(Nearest)`）。

验证：

- 测试 `rows_draw_a_line_number_gutter_without_an_address_column`：行号在代码左侧、两行行号等宽同起点、
  正文从行号后开始（不再是 140 px 地址列之后）；
- 测试 `clicking_a_row_moves_the_cursor`：点第 2 行后游标为 1，`↑` 回到 0；
- 测试 `every_row_carries_the_spans_and_colours_of_its_own_text`：行内 span 与 `StyledText` 的
  `(range, HighlightStyle)` 一一对应，颜色取自对应类别；
- `syntax` 模块 9 项单元测试：关键字/类型/寄存器/数字、`sub_`/`loc_` 与调用名、字符串转义与未闭合、
  注释吞到行尾、`0x`/浮点/后缀、span 顺序与 UTF-8 字符边界、两套主题下七类颜色互不相同；
- 截图 `spike/gpui-decompile.png`（深色）与 `spike/gpui-decompile-light.png`（浅色），钩子
  `RECRAFT_GPUI_DECOMPILE=1` 让截图直接停在「反编译」标签；
- `cargo test --manifest-path crates/recraft-ui-gpui/Cargo.toml`：**62 项通过、6 项本地夹具忽略**；
  该 crate 的 clippy 告警与改动前一致（`pseudo.rs` 那条 collapsible-if 是原有代码搬过来的）。

已知边界：正文过长时仍靠 `overflow_hidden` 截断，没有 egui 的横向滚动；行号槽宽度按 8 px/位估算
（12 px Consolas 约 6.6 px/字符，行号右对齐，多出的余量只是行号左侧的空白，不会挤到正文），
未做字体度量。

### 2026-12-07 追记（十四）：字符串窗口对齐 egui

用户反馈「字符串窗口内容是灰色的，无法点击」。根因两条：

1. **灰**：列表行把整行文字写死成 `0xd4d4d4`（深色主题下看着没毛病，浅色主题就是白底浅灰），
   而且每行只是 `format!("{:?}  ({} B)", text, len)` 的一个字符串，没有列；
2. **点不动**：行有 `on_click → jump_to`，但反汇编和字符串在**同一个标签条**里，点击只同步了背后
   那个看不见的标签，界面上没有任何反馈（没有选中态、没有跳转），看上去就是死行。

按 egui 的 `strings_list` 重做这个窗格：

1. **四列 + 列头**：地址（`段:16位地址`，无段时纯地址）/ 长度（8 位十六进制，右对齐）/ 类型
   （`C` / `C16`）/ 字符串；标题为「地址 / 长度 / 类型 / 字符串」。颜色全部走主题：
   `Listing` 的 `addr` / `bytes` / `mnemonic`，正文用 `theme::text()`，浅色主题下是深色字。
   数据不再是拼好的字符串，而是 `StringRow { addr, segment, len, enc, kind, text }`
   （`Workspace::strings_rows`），由 `read_strings` 一次读出，重建字符串后同样刷新。
2. **可点击**：行有悬停底色与 `cursor_pointer`；选中态按**地址**记（`Workspace::strings_selected`，
   与 egui 的 `list_sel` 一样按 key 存，过滤/重建后仍指着同一条），点击即选中并同步反汇编
   （egui 的 `SyncDisasm`），双击再通过 `Workspace::focus_request` → `Shell::focus_pane` 抬起
   「反汇编」标签（IDA 的字符串窗口就是这样打开地址的）。
3. **页脚与过滤**：底部「行 N / 总数」+ 原来的「最小长度 N - + 重建」；过滤条抽成
   `PaneView::filter_bar` 供各列表复用，过滤按字符串正文匹配，无匹配时提示
   「（过滤后没有匹配项）」。

验证：

- 测试 `strings_pane_aligns_columns_and_rows_are_clickable`：列头四列从左到右、正文列占满剩余宽度；
  单击选中第 2 行（`strings_selected` 为该地址）、双击置 `focus_request = Some(Pane::View)`；
  过滤 `hello` 后只剩一行（被过滤的行不再绘制）；
- 测试 `string_rows_spell_idas_columns`：`段:地址`、无段时纯地址、`C` / `C16` 类型字母；
- 截图 `spike/gpui-strings.png`（浅色）与 `spike/gpui-strings-dark.png`（深色，列细节见
  `spike/gpui-strings-dark-detail.png`），钩子 `RECRAFT_GPUI_STRINGS_TAB=1` 停在「字符串」标签；
- `cargo test --manifest-path crates/recraft-ui-gpui/Cargo.toml`：**64 项通过、6 项本地夹具忽略**。

与 egui 仍有的差别（本轮不做）：没有「隐藏表头」勾选（HEADER 段的字符串照常列出）、没有
「编辑 / 删除 / 恢复字符串」按钮与右键菜单（gpui 侧还没有字符串编辑的写回通道）、没有横向滚动、
行上没有 hover tooltip。

### 2026-12-07 追记（十五）：无工程启动落在「反汇编」

用户反馈「在没有项目打开时，默认在反汇编窗口」。复现：先用工程停在「字符串」标签，退出后不带工程
再启动，窗口会按持久化的 dock 树恢复成「字符串」标签（空态），而不是反汇编里的欢迎页。

修法：`Shell::render` 的第一帧，如果还没有会话（没打开工程），把主区切到 `Pane::View`
（`focus_pane`）——欢迎页就在这个标签里；之后不再干预，用户点别的标签不会被抢回去。关闭工程走
`load_project(None)`，本来就用默认布局（反汇编在最前），这条路径不变。

验证：

- 测试 `startup_without_a_project_opens_on_the_listing`：无工程启动后 `last_focused == Pane::View`
  且欢迎页按钮已画（`welcome-import`），随后手动切到「字符串」保持不动；
- `closing_the_project_falls_back_to_the_demo_workspace` 补一条断言：关闭工程后欢迎页重新出现；
- 截图 `spike/gpui-start-no-project.png`（持久化布局停在字符串、无工程启动 → 反汇编 + 欢迎页）；
- `cargo test --manifest-path crates/recraft-ui-gpui/Cargo.toml`：**65 项通过、6 项本地夹具忽略**。

### 2026-12-13 追记（十六）：第三轮密度对齐与剩余边界

这一轮先补功能，再顺手对齐了几处一眼能看出的表现差异：

1. **状态栏左侧**恢复 IDA 的「AU: 空闲 / AU: idle」（egui 一直如此），分析运行时仍
   优先显示「分析中… N.Ns」；
2. **字符串行 tooltip** 补上，内容与 egui 的 `on_hover_text` 同构：
   `原文 · N bytes · enc K`（没有 hover 会导致长字符串被截断后无从查看）；
3. **缩放入口**（ADR-017 D3）把尺寸/字号统一走 `metrics::px`，菜单栏 34 / 导航条 40 /
   状态栏 24 与 egui 同值并按比例缩放；菜单栏/状态栏 `flex_none()`，不再被 dock 最小高度挤扁；
4. **窗口打开**仍按 `gpui-state.json` 的尺寸与缩放恢复，和 egui 的 `layout.json` 各存各的。

仍与 egui 不同、且**本轮不做**的边界（避免"看起来已完成"的误解）：

- 反编译视图超长行仍是 `overflow_hidden` 截断，没有 egui 的横向滚动；`uniform_list` 没有
  横向虚拟化，做需要换容器；
- AI 面板没有 egui 的「分析助手 / 结果」两个分组标题（工具条、消息流、设置都在）；
- 函数行前的 `ƒ` 与 AI 面板的 `»`：ADR-018 追记十二已记录"用户未选"，保持不做；AI 面板的设置入口已由 2026-12-19 的 AI 设置窗口恢复取代（工具栏「设置」、状态行与 选项 → AI 设置…）；
- dock 分栏宽度是像素值，缩放后不按比例重算（见 ADR-017 D3 的边界说明）；
- 行号槽宽度仍按 8 px/位估算，没有做字体度量。
- 程序化切 tab（`DockArea::select_panel`，F 键/菜单/Tab 都走它）后，标签栏高亮仍停在旧
  标签；内容与键盘焦点已经切对，手动点标签后恢复正常。这是 gpui-kit dock 的行为，见
  ADR-017 补充（七）；没有用重建 dock 布局的方式绕过，因为会重置用户分栏。
