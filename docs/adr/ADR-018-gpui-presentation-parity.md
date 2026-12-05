# ADR-018 gpui 表现层对齐（第二轮）

- 状态：进行中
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
| P6 | 菜单项数量与可用性 | 文件 / 编辑 / 跳转 / 搜索 / 视图 / 选项 / 窗口 / MCP / 帮助（9 项，多数有子项） | ✅ 9 项菜单全部可点开且有可执行条目：文件（打开/关闭/最近）、编辑（撤销/重做/重命名/注释）、跳转（跳转地址/后退/前进）、搜索（函数/字符串/名称）、视图（13 个面板）、选项（主题/字节列）、窗口（重置布局）、MCP（启动/停止）、帮助（交叉引用/关于）；测试 `menu_bar_opens_and_every_menu_has_items`；截图 `spike/gpui-menubar.png` | 截图 + 点击展开测试 |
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
| P7 | 主区标签构成 | 反汇编 / 反编译 / 交叉 / 十六进制 / 字符串 / 本地类型 / 导入 / 导出（8 个平铺） | ✅ 主区标签改为 反汇编 / 伪代码 / 交叉引用 / 十六进制 / 字符串 / 结构体 / 导入 / 导出 / 图形概览；左栏只留 函数 与 名称/段，右栏 AI/MCP，底部 输出。截图 `spike/gpui-close.png`，测试 `reset_layout_keeps_every_pane` 仍通过 | 截图 |
| P8 | 标签可关闭 | 每个标签带 × | 🟡 已确认 gpui-base 提供 `Panel::closable` 与 `DockSkin::set_close_button_visible(true)`，并已在 shell 里打开该开关；但静态渲染里看不到 ×，怀疑只在悬停时出现，**尚未用悬停模拟验证** | 悬停测试 + 点击关闭后标签消失 |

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
