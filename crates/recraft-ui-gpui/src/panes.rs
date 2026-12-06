// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Dock panes of the gpui-kit UI (ADR-016).
//!
//! `View` renders the listing; `Functions` / `Names` / `Strings` / `Segments`
//! render real session data and jump the listing on click (S3). The remaining
//! panes still show a placeholder until their stage lands.

use std::sync::Arc;

use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    MouseButton, Render, TestSupportExt, Window, div, px, rgb, uniform_list,
};

use crate::workspace::{StringRow, Workspace};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pane {
    View,
    Pseudo,
    Hex,
    Functions,
    Strings,
    Imports,
    Exports,
    Names,
    Segments,
    Structs,
    GraphOverview,
    Xrefs,
    Mcp,
    Ai,
    Output,
}

// `all`/`key` feed the Views menu and layout persistence in S5.
#[allow(dead_code)]
impl Pane {
    /// Dock order in the default workspace layout, mirroring IDA.
    pub fn all() -> [Pane; 13] {
        [
            Pane::View,
            Pane::Pseudo,
            Pane::Hex,
            Pane::Strings,
            Pane::Structs,
            Pane::Imports,
            Pane::Exports,
            Pane::Names,
            Pane::Segments,
            Pane::Functions,
            Pane::GraphOverview,
            Pane::Xrefs,
            Pane::Output,
        ]
    }

    /// Stable id, identical to the egui build's `Pane::key()` so persisted
    /// layouts and tests can be compared across the two UIs.
    pub fn key(self) -> &'static str {
        match self {
            Pane::View => "pane_disassembly",
            Pane::Pseudo => "pane_pseudo",
            Pane::Hex => "pane_hex",
            Pane::Functions => "pane_functions",
            Pane::Strings => "pane_strings",
            Pane::Imports => "pane_imports",
            Pane::Exports => "pane_exports",
            Pane::Names => "pane_names",
            Pane::Segments => "pane_segments",
            Pane::Structs => "pane_structs",
            Pane::GraphOverview => "pane_graph_overview",
            Pane::Xrefs => "pane_xrefs",
            Pane::Mcp => "pane_mcp",
            Pane::Ai => "pane_ai",
            Pane::Output => "pane_output",
        }
    }

    pub fn title(self, lang: crate::i18n::Lang) -> &'static str {
        use crate::i18n::pick;
        match self {
            Pane::View => pick(lang, "反汇编", "Listing"),
            Pane::Pseudo => pick(lang, "反编译", "Decompile"),
            Pane::Hex => pick(lang, "十六进制", "Hex"),
            Pane::Functions => pick(lang, "函数", "Functions"),
            Pane::Strings => pick(lang, "字符串", "Strings"),
            Pane::Imports => pick(lang, "导入", "Imports"),
            Pane::Exports => pick(lang, "导出", "Exports"),
            Pane::Names => pick(lang, "名称", "Names"),
            Pane::Segments => pick(lang, "段", "Segments"),
            Pane::Structs => pick(lang, "本地类型", "Local types"),
            Pane::GraphOverview => pick(lang, "图形概览", "Graph"),
            Pane::Xrefs => pick(lang, "交叉", "Xrefs"),
            Pane::Mcp => pick(lang, "MCP", "MCP"),
            Pane::Ai => pick(lang, "AI 助手", "AI"),
            Pane::Output => pick(lang, "输出", "Output"),
        }
    }
}

pub struct PaneView {
    kind: Pane,
    workspace: Entity<Workspace>,
    focus: FocusHandle,
    /// Shared language cell: the dock label follows a language switch live.
    lang_cell: std::sync::Arc<std::sync::atomic::AtomicU8>,
}

/// Strings window column widths. egui fits its columns to the widest literal;
/// fixed widths keep every row aligned without measuring each string.
const STRING_ADDR_W: f32 = 180.0;
const STRING_LEN_W: f32 = 64.0;
const STRING_TYPE_W: f32 = 34.0;

#[allow(dead_code)]
impl PaneView {
    pub fn new(kind: Pane, workspace: Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        let lang_cell = workspace.read(cx).lang_cell.clone();
        // Repaint whenever the workspace changes: the dock caches panel views, so a
        // workspace-only change (filter text, selected function row) would otherwise
        // not reach the panel until something else invalidates it.
        cx.observe(&workspace, |_, _, cx| cx.notify()).detach();
        Self {
            kind,
            workspace,
            focus: cx.focus_handle(),
            lang_cell,
        }
    }

    pub fn kind(&self) -> Pane {
        self.kind
    }
}

impl BasePanel for PaneView {
    /// The dock renders this as the tab label and persists it as the panel name,
    /// so it carries the language rather than a stable id. The language lives in a
    /// shared cell, so switching it relabels the tabs without a rebuild; both
    /// languages are registered by name so either layout can be restored.
    fn panel_name(&self) -> &'static str {
        self.kind.title(lang_of(&self.lang_cell))
    }
}

impl Panel for PaneView {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.kind.title(lang_of(&self.lang_cell))
    }
}

impl EventEmitter<PanelEvent> for PaneView {}

impl Focusable for PaneView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl PaneView {
    /// A list pane with its substring filter bar (ADR-017 A1).
    ///
    /// The bar captures keys through plain closures over the workspace handle, so
    /// it does not need `&mut Context<PaneView>` while the render arm still holds
    /// a read guard on the workspace.
    fn filtered_list(
        &self,
        key: &'static str,
        id: &'static str,
        empty: &'static str,
        rows: Arc<Vec<(u64, String)>>,
        total: usize,
        cursor: usize,
        lang: crate::i18n::Lang,
        filter: String,
    ) -> AnyElement {
        div()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(self.filter_bar(key, id, rows.len(), total, &filter))
            .child(div().flex_1().min_h_0().child(list_pane(
                id,
                empty,
                rows,
                total,
                cursor,
                lang,
                self.workspace.clone(),
            )))
            .into_any_element()
    }

    /// The substring filter bar a list pane carries: focus ring, typed text and
    /// the `M / N` count.
    fn filter_bar(
        &self,
        key: &'static str,
        id: &'static str,
        shown: usize,
        total: usize,
        filter: &str,
    ) -> AnyElement {
        let ws = self.workspace.clone();
        let focus = self.focus.clone();
        div()
            .id(gpui_kit::ElementId::Name(
                format!("list-filter-{id}").into(),
            ))
            .test_support()
            .track_focus(&focus)
            .h(px(22.0))
            .min_w_0()
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .bg(rgb(crate::theme::surface_1()))
            .border_b_1()
            .border_color(rgb(crate::theme::border()))
            .text_size(px(11.5))
            .text_color(rgb(crate::theme::muted()))
            .cursor_text()
            .on_mouse_down(gpui_kit::MouseButton::Left, {
                let focus = focus.clone();
                move |_event, window, cx| window.focus(&focus, cx)
            })
            .on_key_down(
                move |event: &gpui_kit::KeyDownEvent, _window, cx: &mut gpui_kit::App| {
                    let mut text = ws.read(cx).filter_of(key).to_owned();
                    match event.keystroke.key.as_str() {
                        "escape" => text.clear(),
                        "backspace" => {
                            text.pop();
                        }
                        _ => {
                            let typed = event
                                .keystroke
                                .key_char
                                .clone()
                                .unwrap_or_else(|| event.keystroke.key.clone());
                            if typed.chars().count() == 1 {
                                text.push_str(&typed);
                            }
                        }
                    }
                    ws.update(cx, |workspace, cx| {
                        workspace.set_filter(key, text);
                        cx.notify();
                    });
                },
            )
            .child(div().child("过滤"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_nowrap()
                    .text_color(rgb(crate::theme::text()))
                    .child(filter.to_owned()),
            )
            .child(div().text_size(px(10.5)).child(show_count(shown, total)))
            .child(div().text_size(px(10.5)).child("Esc 清空"))
            .into_any_element()
    }

    /// IDA's Strings window (egui's `strings_list`): filter bar, a column header,
    /// the rows, and the minimum-length controls with `行 N / 总数`.
    ///
    /// A click selects the row and syncs the disassembly cursor (egui's
    /// `SyncDisasm`); a double click also raises the listing tab, which is how
    /// IDA's Strings window opens a string.
    fn strings_pane(
        &self,
        rows: Arc<Vec<StringRow>>,
        selected: Option<u64>,
        min_len: usize,
        filter: String,
    ) -> AnyElement {
        let lang = lang_of(&self.lang_cell);
        let mut visible: Vec<usize> = Vec::with_capacity(rows.len());
        if filter.is_empty() {
            visible.extend(0..rows.len());
        } else {
            let needle = filter.to_lowercase();
            for (index, row) in rows.iter().enumerate() {
                if row.text.to_lowercase().contains(&needle) {
                    visible.push(index);
                }
            }
        }
        let visible = Arc::new(visible);
        let bar = self.filter_bar(
            "pane_strings",
            "list-strings",
            visible.len(),
            rows.len(),
            &filter,
        );
        if rows.is_empty() {
            return div()
                .size_full()
                .min_w_0()
                .flex()
                .flex_col()
                .child(bar)
                .child(
                    div()
                        .p_4()
                        .text_size(px(12.5))
                        .text_color(rgb(crate::theme::muted()))
                        .child(crate::i18n::pick(
                            lang,
                            "字符串：空（未打开工程或没有条目）",
                            "Strings: empty (no project or no entries)",
                        )),
                )
                .into_any_element();
        }

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .h(px(20.0))
            .px_2()
            .bg(rgb(crate::theme::surface_1()))
            .border_b_1()
            .border_color(rgb(crate::theme::border()))
            .text_size(px(11.0))
            .text_color(rgb(crate::theme::muted()))
            .child(
                div()
                    .w(px(STRING_ADDR_W))
                    .flex_none()
                    .child(crate::i18n::pick(lang, "地址", "Address")),
            )
            .child(
                div()
                    .w(px(STRING_LEN_W))
                    .flex_none()
                    .text_right()
                    .child(crate::i18n::pick(lang, "长度", "Length")),
            )
            .child(
                div()
                    .w(px(STRING_TYPE_W))
                    .flex_none()
                    .child(crate::i18n::pick(lang, "类型", "Type")),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(crate::i18n::pick(lang, "字符串", "String")),
            );

        let body = if visible.is_empty() {
            div()
                .size_full()
                .p_4()
                .text_size(px(12.0))
                .text_color(rgb(crate::theme::muted()))
                .child(crate::i18n::pick(
                    lang,
                    "（过滤后没有匹配项）",
                    "(no match for this filter)",
                ))
                .into_any_element()
        } else {
            let listing = crate::theme::listing();
            let list_rows = rows.clone();
            let list_visible = visible.clone();
            let ws = self.workspace.clone();
            div()
                .size_full()
                .min_w_0()
                .overflow_hidden()
                .child(
                    uniform_list(
                        "list-strings-rows",
                        visible.len(),
                        move |range, _window, _cx| {
                            let mut out = Vec::with_capacity(range.len());
                            for slot in range {
                                let row = &list_rows[list_visible[slot]];
                                let addr = row.addr;
                                let ws = ws.clone();
                                out.push(
                                    div()
                                        .id(("string-row", slot))
                                        .test_support()
                                        .h(px(20.0))
                                        .w(px(0.0))
                                        .min_w_full()
                                        .px_2()
                                        .flex()
                                        .flex_row()
                                        .gap_2()
                                        .items_center()
                                        .text_size(px(12.0))
                                        .font_family("Consolas")
                                        .line_height(px(18.0))
                                        .whitespace_nowrap()
                                        .when(selected == Some(addr), |row| {
                                            row.bg(rgb(crate::theme::selection()))
                                        })
                                        .hover(|style| style.bg(rgb(crate::theme::surface_2())))
                                        .cursor_pointer()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            move |event, _window, cx| {
                                                let open = event.click_count >= 2;
                                                ws.update(cx, |workspace, cx| {
                                                    workspace.strings_selected = Some(addr);
                                                    if open {
                                                        // The listing shares this pane's tab strip, so
                                                        // opening the address has to raise that tab.
                                                        workspace.focus_request = Some(Pane::View);
                                                    }
                                                    workspace
                                                        .jump_to(recraft_common::Address(addr), cx);
                                                    cx.notify();
                                                });
                                            },
                                        )
                                        .child(
                                            div()
                                                .id(("string-addr", slot))
                                                .test_support()
                                                .w(px(STRING_ADDR_W))
                                                .flex_none()
                                                .text_color(rgb(listing.addr))
                                                .child(row.address_text()),
                                        )
                                        .child(
                                            div()
                                                .id(("string-len", slot))
                                                .test_support()
                                                .w(px(STRING_LEN_W))
                                                .flex_none()
                                                .text_right()
                                                .text_color(rgb(listing.bytes))
                                                .child(format!("{:08X}", row.len)),
                                        )
                                        .child(
                                            div()
                                                .id(("string-kind", slot))
                                                .test_support()
                                                .w(px(STRING_TYPE_W))
                                                .flex_none()
                                                .text_color(rgb(listing.mnemonic))
                                                .child(row.encoding_text()),
                                        )
                                        .child(
                                            div()
                                                .id(("string-text", slot))
                                                .test_support()
                                                .flex_1()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .text_color(rgb(crate::theme::text()))
                                                .child(row.text.clone()),
                                        ),
                                );
                            }
                            out
                        },
                    )
                    .h_full()
                    .w_full(),
                )
                .into_any_element()
        };

        // egui's footer: `行 N / 总数`, then the Setup controls this UI keeps inline.
        let line = selected
            .and_then(|addr| visible.iter().position(|&index| rows[index].addr == addr))
            .map(|position| position + 1)
            .unwrap_or(1);
        let up = self.workspace.clone();
        let down = self.workspace.clone();
        let rebuild = self.workspace.clone();
        let footer = div()
            .h(px(24.0))
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .bg(rgb(crate::theme::surface_1()))
            .border_t_1()
            .border_color(rgb(crate::theme::border()))
            .text_size(px(11.0))
            .text_color(rgb(crate::theme::muted()))
            .child(format!(
                "{} {line} / {}",
                crate::i18n::pick(lang, "行", "Row"),
                visible.len()
            ))
            .child(div().flex_1())
            .child(format!("最小长度 {min_len}"))
            .child(
                div()
                    .id("strings-minus")
                    .cursor_pointer()
                    .px_1()
                    .child("-")
                    .on_click(move |_e, _w, cx: &mut App| {
                        up.update(cx, |workspace, cx| {
                            let next = workspace.strings_min_len.saturating_sub(1);
                            workspace.rebuild_strings(next, cx);
                        });
                    }),
            )
            .child(
                div()
                    .id("strings-plus")
                    .cursor_pointer()
                    .px_1()
                    .child("+")
                    .on_click(move |_e, _w, cx: &mut App| {
                        down.update(cx, |workspace, cx| {
                            let next = workspace.strings_min_len + 1;
                            workspace.rebuild_strings(next, cx);
                        });
                    }),
            )
            .child(
                div()
                    .id("strings-rebuild")
                    .cursor_pointer()
                    .px_1()
                    .child("重建")
                    .on_click(move |_e, _w, cx: &mut App| {
                        rebuild.update(cx, |workspace, cx| {
                            let min = workspace.strings_min_len;
                            workspace.rebuild_strings(min, cx);
                        });
                    }),
            );

        div()
            .size_full()
            .min_w_0()
            .flex()
            .flex_col()
            .child(bar)
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
            .child(footer)
            .into_any_element()
    }
}

impl Render for PaneView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.workspace.read(cx);
        match self.kind {
            Pane::View if !workspace.has_session() => {
                welcome(&self.workspace, &workspace.recent, workspace.lang).into_any_element()
            }
            Pane::View => workspace.disasm.clone().into_any_element(),
            Pane::Functions if !workspace.has_session() => div()
                .size_full()
                .p_4()
                .text_size(px(12.5))
                .text_color(rgb(crate::theme::muted()))
                .child(crate::i18n::pick(
                    workspace.lang,
                    "还没有函数 —— 导入可执行文件后会自动分析。",
                    "No functions yet — importing an executable analyses it automatically.",
                ))
                .into_any_element(),
            Pane::Functions => self.filtered_list(
                "pane_functions",
                "list-functions",
                "函数",
                workspace.rows_for("pane_functions"),
                workspace.total_rows("pane_functions"),
                workspace.function_cursor,
                workspace.lang,
                workspace.filter_of("pane_functions").to_owned(),
            ),
            Pane::Xrefs => self.filtered_list(
                "pane_xrefs",
                "list-xrefs",
                "交叉引用",
                workspace.rows_for("pane_xrefs"),
                workspace.total_rows("pane_xrefs"),
                workspace.function_cursor,
                workspace.lang,
                workspace.filter_of("pane_xrefs").to_owned(),
            ),
            Pane::Names => self.filtered_list(
                "pane_names",
                "list-names",
                "名称",
                workspace.rows_for("pane_names"),
                workspace.total_rows("pane_names"),
                workspace.function_cursor,
                workspace.lang,
                workspace.filter_of("pane_names").to_owned(),
            ),
            Pane::Strings => self.strings_pane(
                workspace.strings_rows.clone(),
                workspace.strings_selected,
                workspace.strings_min_len,
                workspace.filter_of("pane_strings").to_owned(),
            ),
            Pane::Structs => {
                if let Some(draft) = workspace.struct_draft.clone() {
                    struct_form(&draft, self.focus.clone(), self.workspace.clone())
                } else {
                    let ws = self.workspace.clone();
                    div()
                        .size_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(div().flex_1().min_h_0().child(text_pane(
                            "pane-structs-lines",
                            "结构体",
                            workspace.struct_rows(),
                            self.workspace.clone(),
                        )))
                        .child(
                            div()
                                .h(px(24.0))
                                .px_2()
                                .flex()
                                .items_center()
                                .bg(rgb(crate::theme::surface_1()))
                                .text_size(px(11.0))
                                .text_color(rgb(crate::theme::accent()))
                                .child(
                                    div()
                                        .id("struct-new")
                                        .test_support()
                                        .cursor_pointer()
                                        .child("新建结构体")
                                        .on_click(move |_e, _w, cx: &mut gpui_kit::App| {
                                            ws.update(cx, |workspace, cx| {
                                                workspace.struct_draft = Some(
                                                    crate::workspace::StructDraft::with_defaults(),
                                                );
                                                cx.notify();
                                            });
                                        }),
                                ),
                        )
                        .into_any_element()
                }
            }
            Pane::Ai => ai_pane(&workspace.ai, self.workspace.clone()),
            Pane::Mcp => mcp_pane(
                &workspace.mcp,
                workspace.mcp_snippet(),
                self.workspace.clone(),
            ),
            Pane::GraphOverview => crate::graph::pane(
                &workspace.graph,
                &workspace.graph_view,
                self.workspace.clone(),
            ),
            Pane::Imports => self.filtered_list(
                "pane_imports",
                "list-imports",
                "导入",
                workspace.rows_for("pane_imports"),
                workspace.total_rows("pane_imports"),
                workspace.function_cursor,
                workspace.lang,
                workspace.filter_of("pane_imports").to_owned(),
            ),
            Pane::Exports => self.filtered_list(
                "pane_exports",
                "list-exports",
                "导出",
                workspace.rows_for("pane_exports"),
                workspace.total_rows("pane_exports"),
                workspace.function_cursor,
                workspace.lang,
                workspace.filter_of("pane_exports").to_owned(),
            ),
            Pane::Output => text_pane(
                "pane-output-lines",
                "输出",
                workspace.log.clone(),
                self.workspace.clone(),
            ),
            Pane::Segments => self.filtered_list(
                "pane_segments",
                "list-segments",
                "段",
                workspace.rows_for("pane_segments"),
                workspace.total_rows("pane_segments"),
                workspace.function_cursor,
                workspace.lang,
                workspace.filter_of("pane_segments").to_owned(),
            ),
            Pane::Pseudo => workspace.pseudo_view.clone().into_any_element(),
            Pane::Hex => text_pane(
                "pane-hex-lines",
                "十六进制",
                workspace.hex.clone(),
                self.workspace.clone(),
            ),
        }
    }
}

/// The start screen egui shows when no project is loaded: what the app is, the two
/// open paths, the recent list and the shortcut card.
fn welcome(
    workspace: &gpui_kit::Entity<crate::workspace::Workspace>,
    recent: &[std::path::PathBuf],
    lang: crate::i18n::Lang,
) -> impl IntoElement {
    let pick = |zh: &'static str, en: &'static str| crate::i18n::pick(lang, zh, en);
    let request = {
        let workspace = workspace.clone();
        move |wanted: crate::workspace::WelcomeRequest| {
            let workspace = workspace.clone();
            move |_event: &gpui_kit::ClickEvent,
                  _window: &mut gpui_kit::Window,
                  cx: &mut gpui_kit::App| {
                workspace.update(cx, |workspace, cx| {
                    workspace.pending_request = Some(wanted.clone());
                    cx.notify();
                });
            }
        }
    };
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_6()
        .child(
            div()
                .text_size(px(20.0))
                .text_color(rgb(crate::theme::text()))
                .child(pick(
                    "ReCraft —— 二进制逆向工作台",
                    "ReCraft — a binary reverse-engineering workbench",
                )),
        )
        .child(
            div()
                .text_size(px(12.0))
                .text_color(rgb(crate::theme::muted()))
                .child(pick(
                    "把 .rcraft 项目或 PE/ELF 二进制拖进窗口，或：",
                    "Drop a .rcraft project or a PE/ELF binary here, or:",
                )),
        )
        .child(
            div()
                .flex()
                .gap_2()
                .child(
                    div()
                        .id("welcome-import")
                        .test_support()
                        .px_3()
                        .py_1()
                        .rounded_sm()
                        .bg(rgb(crate::theme::accent()))
                        .text_color(rgb(crate::theme::surface_0()))
                        .cursor_pointer()
                        .child(pick("导入可执行文件…", "Import executable…"))
                        .on_click(request(crate::workspace::WelcomeRequest::ImportFile)),
                )
                .child(
                    div()
                        .id("welcome-open")
                        .test_support()
                        .px_3()
                        .py_1()
                        .rounded_sm()
                        .border_1()
                        .border_color(rgb(crate::theme::border()))
                        .text_color(rgb(crate::theme::text()))
                        .cursor_pointer()
                        .child(pick("打开项目…", "Open project…"))
                        .on_click(request(crate::workspace::WelcomeRequest::OpenProject)),
                ),
        )
        .child(
            div()
                .mt_2()
                .text_size(px(11.0))
                .text_color(rgb(crate::theme::muted()))
                .child(pick("最近打开", "Recently opened")),
        )
        .children(recent.iter().take(6).cloned().map(|path| {
            let label = path.display().to_string();
            div()
                .id(gpui_kit::ElementId::Name(
                    format!("welcome-recent-{label}").into(),
                ))
                .test_support()
                .px_2()
                .py_1()
                .rounded_sm()
                .border_1()
                .border_color(rgb(crate::theme::border()))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(crate::theme::surface_2())))
                .child(div().text_size(px(12.0)).child(label))
                .on_click(request(crate::workspace::WelcomeRequest::OpenRecent(
                    path.clone(),
                )))
        }))
        .children(recent.is_empty().then(|| {
            div()
                .px_2()
                .py_1()
                .text_size(px(11.0))
                .text_color(rgb(crate::theme::muted()))
                .child(pick(
                    "（导入一个文件后会出现在这里）",
                    "(opened files show up here)",
                ))
        }))
        .child(
            div()
                .mt_2()
                .text_size(px(11.0))
                .text_color(rgb(crate::theme::muted()))
                .child(pick(
                    "快捷键：F5 反汇编 · Tab 切换视图 · G 跳转 · N 改名 · ; 注释",
                    "Keys: F5 disassembly · Tab switch view · G goto · N rename · ; comment",
                )),
        )
}
/// A clickable address list (functions, names, strings, segments).
///
/// `uniform_list` is the framework's virtualized list: it only builds the
/// visible rows, so a 3.5k-string sample costs the same as a 20-row one.
/// IDA's function window: a column header (name / segment / offset / length), the
/// rows, and a `行 N / 总数` footer. The row text is `name seg+off len`.
fn functions_list(
    empty: &'static str,
    rows: Arc<Vec<(u64, String)>>,
    total: usize,
    cursor: usize,
    lang: crate::i18n::Lang,
    workspace: Entity<Workspace>,
) -> AnyElement {
    let header = div()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .h(px(20.0))
        .px_2()
        .bg(rgb(crate::theme::surface_1()))
        .border_b_1()
        .border_color(rgb(crate::theme::border()))
        .text_size(px(11.0))
        .text_color(rgb(crate::theme::muted()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(crate::i18n::pick(lang, "函数名", "Function")),
        )
        .child(
            div()
                .w(px(64.0))
                .flex_none()
                .child(crate::i18n::pick(lang, "段", "Segment")),
        )
        .child(
            div()
                .w(px(52.0))
                .flex_none()
                .text_right()
                .child(crate::i18n::pick(lang, "偏移", "Offset")),
        )
        .child(
            div()
                .w(px(44.0))
                .flex_none()
                .text_right()
                .child(crate::i18n::pick(lang, "长度", "Length")),
        );
    let body = if rows.is_empty() {
        div()
            .size_full()
            .p_4()
            .text_size(px(12.5))
            .text_color(rgb(crate::theme::muted()))
            .child(format!("{empty}：空（未打开工程或没有条目）"))
            .into_any_element()
    } else {
        div()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .child(
                uniform_list(
                    "list-functions-rows",
                    rows.len(),
                    move |range, _window, _cx| {
                        let mut out = Vec::with_capacity(range.len());
                        for ix in range {
                            let (addr, text) = &rows[ix];
                            let addr = *addr;
                            let (label, segment, offset, length) = split_function_row(text);
                            let ws = workspace.clone();
                            out.push(
                                div()
                                    .id(("function-row", ix))
                                    .test_support()
                                    .h(px(20.0))
                                    .w(px(0.0))
                                    .min_w_full()
                                    .px_2()
                                    .flex()
                                    .flex_row()
                                    .gap_2()
                                    .items_center()
                                    .text_size(px(12.0))
                                    .font_family("Consolas")
                                    .line_height(px(18.0))
                                    .whitespace_nowrap()
                                    .text_color(rgb(crate::theme::text()))
                                    .when(ix == cursor, |row| {
                                        row.bg(rgb(crate::theme::selection()))
                                            .text_color(rgb(crate::theme::text()))
                                    })
                                    .hover(|style| style.bg(rgb(crate::theme::surface_2())))
                                    .cursor_pointer()
                                    .on_click(move |_, _window, cx| {
                                        crate::shell::note_click();
                                        ws.update(cx, |workspace, cx| {
                                            workspace.function_cursor = ix;
                                            workspace.jump_to(recraft_common::Address(addr), cx);
                                            cx.notify();
                                        });
                                    })
                                    .child(div().flex_1().min_w_0().overflow_hidden().child(label))
                                    .child(
                                        div()
                                            .w(px(64.0))
                                            .flex_none()
                                            .text_color(rgb(crate::theme::muted()))
                                            .child(segment),
                                    )
                                    .child(
                                        div()
                                            .w(px(52.0))
                                            .flex_none()
                                            .text_right()
                                            .text_color(rgb(crate::theme::muted()))
                                            .child(offset),
                                    )
                                    .child(
                                        div().w(px(44.0)).flex_none().text_right().child(length),
                                    ),
                            );
                        }
                        out
                    },
                )
                .h_full()
                .w_full(),
            )
            .into_any_element()
    };
    let shown = if total == 0 {
        0
    } else {
        cursor.min(total.saturating_sub(1)) + 1
    };
    div()
        .size_full()
        .min_w_0()
        .flex()
        .flex_col()
        .child(header)
        .child(div().flex_1().min_h_0().child(body))
        .child(
            div()
                .h(px(20.0))
                .px_2()
                .flex()
                .items_center()
                .bg(rgb(crate::theme::surface_1()))
                .border_t_1()
                .border_color(rgb(crate::theme::border()))
                .text_size(px(11.0))
                .text_color(rgb(crate::theme::muted()))
                .child(format!(
                    "{} {shown} / {total}",
                    crate::i18n::pick(lang, "行", "Row")
                )),
        )
        .into_any_element()
}

/// Split `name seg+off len` back into its four display columns.
fn split_function_row(text: &str) -> (String, String, String, String) {
    let mut parts = text.rsplitn(3, ' ');
    let length = parts.next().unwrap_or_default().to_owned();
    let middle = parts.next().unwrap_or_default();
    let label = parts.next().unwrap_or_default().to_owned();
    let (segment, offset) = middle
        .rsplit_once('+')
        .map(|(segment, offset)| (segment.to_owned(), offset.to_owned()))
        .unwrap_or_else(|| (middle.to_owned(), String::new()));
    (label, segment, offset, length)
}
fn list_pane(
    id: &'static str,
    empty: &'static str,
    rows: Arc<Vec<(u64, String)>>,
    total: usize,
    cursor: usize,
    lang: crate::i18n::Lang,
    workspace: Entity<Workspace>,
) -> AnyElement {
    if id == "list-functions" {
        return functions_list(empty, rows, total, cursor, lang, workspace);
    }
    // IDA's function window has no address column: name/segment/offset/length.
    let show_addr = id != "list-functions";
    if rows.is_empty() {
        return div()
            .size_full()
            .p_4()
            .text_size(px(12.5))
            .text_color(rgb(crate::theme::muted()))
            .child(format!("{empty}：空（未打开工程或没有条目）"))
            .into_any_element();
    }
    div()
        .size_full()
        // Flex children default to `min-width: auto`, so without this the list
        // refuses to shrink and paint over the neighbouring pane.
        .min_w_0()
        .overflow_hidden()
        .child(
            uniform_list(id, rows.len(), move |range, _window, _cx| {
                let mut out = Vec::with_capacity(range.len());
                for ix in range {
                    let (addr, text) = &rows[ix];
                    let addr = *addr;
                    let ws = workspace.clone();
                    out.push(
                        div()
                            .id(("list-row", ix))
                            .test_support()
                            .h(px(20.0))
                            // `w(0) + min_w_full`: fill the list without letting the
                            // content's intrinsic width set it.
                            .w(px(0.0))
                            .min_w_full()
                            .px_2()
                            .flex()
                            .flex_row()
                            .gap_3()
                            .items_center()
                            .text_size(px(12.0))
                            .font_family("Consolas")
                            .line_height(px(18.0))
                            .whitespace_nowrap()
                            .text_color(rgb(0xd4d4d4))
                            .hover(|style| style.bg(rgb(crate::theme::surface_2())))
                            .cursor_pointer()
                            .on_click(move |_, _window, cx| {
                                ws.update(cx, |workspace, cx| {
                                    workspace.jump_to(recraft_common::Address(addr), cx)
                                });
                            })
                            .when(show_addr, |row| {
                                row.child(
                                    div()
                                        .w(px(132.0))
                                        .flex_none()
                                        .text_color(rgb(0x7f7f7f))
                                        .child(format!("{addr:016X}")),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(text.clone()),
                            ),
                    );
                }
                out
            })
            .h_full()
            .w_full(),
        )
        .into_any_element()
}

/// Full-width monospace text rows (pseudo-C, and later the hex dump): one
/// clickable line per row, no address column.
fn text_pane(
    id: &'static str,
    empty: &'static str,
    rows: Arc<Vec<(u64, String)>>,
    workspace: Entity<Workspace>,
) -> AnyElement {
    if rows.is_empty() {
        return div()
            .size_full()
            .p_4()
            .text_size(px(12.5))
            .text_color(rgb(crate::theme::muted()))
            .child(format!("{empty}：空（未打开工程或没有内容）"))
            .into_any_element();
    }
    div()
        .size_full()
        .min_w_0()
        .overflow_hidden()
        .child(
            uniform_list(id, rows.len(), move |range, _window, _cx| {
                let mut out = Vec::with_capacity(range.len());
                for ix in range {
                    let (addr, text) = &rows[ix];
                    let addr = *addr;
                    let ws = workspace.clone();
                    out.push(
                        div()
                            .id(("text-row", ix))
                            .test_support()
                            .h(px(17.0))
                            .w(px(0.0))
                            .min_w_full()
                            .px_2()
                            .text_size(px(12.5))
                            .line_height(px(17.0))
                            .font_family("Consolas")
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_color(rgb(0xd4d4d4))
                            .hover(|style| style.bg(rgb(crate::theme::surface_2())))
                            .cursor_pointer()
                            .on_click(move |_, _window, cx| {
                                ws.update(cx, |workspace, cx| {
                                    workspace.jump_to(recraft_common::Address(addr), cx)
                                });
                            })
                            .child(text.clone()),
                    );
                }
                out
            })
            .h_full()
            .w_full(),
        )
        .into_any_element()
}

/// The MCP panel: start/stop the GUI-hosted server and show the client config.
fn mcp_pane(
    state: &crate::workspace::McpState,
    snippet: String,
    workspace: Entity<Workspace>,
) -> AnyElement {
    let running = state.running;
    let start_ws = workspace.clone();
    let stop_ws = workspace.clone();
    let line = |label: &'static str, value: String| {
        div()
            .flex()
            .gap_2()
            .child(
                div()
                    .w(px(56.0))
                    .text_color(rgb(crate::theme::muted()))
                    .child(label),
            )
            .child(div().text_color(rgb(0xd4d4d4)).child(value))
    };
    div()
        .size_full()
        .min_w_0()
        .overflow_hidden()
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
        .text_size(px(12.0))
        .child(line("状态", state.status.clone()))
        .child(line("监听", state.bind.clone()))
        .child(line(
            "令牌",
            if state.token.is_empty() {
                "（启动后生成）".to_owned()
            } else {
                state.token.clone()
            },
        ))
        .child(
            div()
                .flex()
                .gap_2()
                .child(
                    div()
                        .px_3()
                        .h(px(24.0))
                        .flex()
                        .items_center()
                        .rounded_sm()
                        .bg(rgb(if running { 0x1a1e24 } else { 0x1f6f7a }))
                        .text_color(rgb(if running { 0x5a6472 } else { 0xe4e7eb }))
                        .cursor_pointer()
                        .id("mcp-start")
                        .when(!running, |this| {
                            this.on_click(move |_, _window, cx| {
                                start_ws.update(cx, |workspace, cx| workspace.mcp_start(cx));
                            })
                        })
                        .child("启动服务器"),
                )
                .child(
                    div()
                        .px_3()
                        .h(px(24.0))
                        .flex()
                        .items_center()
                        .rounded_sm()
                        .bg(rgb(if running { 0x7a3a3a } else { 0x1a1e24 }))
                        .text_color(rgb(if running { 0xe4e7eb } else { 0x5a6472 }))
                        .cursor_pointer()
                        .id("mcp-stop")
                        .when(running, |this| {
                            this.on_click(move |_, _window, cx| {
                                stop_ws.update(cx, |workspace, cx| workspace.mcp_stop(cx));
                            })
                        })
                        .child("停止服务器"),
                ),
        )
        .child(
            div()
                .text_color(rgb(crate::theme::muted()))
                .child("客户端配置（opencode.json 的 mcp.servers.recraft）："),
        )
        .child(
            div()
                .bg(rgb(crate::theme::surface_1()))
                .border_1()
                .border_color(rgb(crate::theme::border()))
                .rounded_sm()
                .p_2()
                .font_family("Consolas")
                .text_size(px(10.5))
                .text_color(rgb(0xd4d4d4))
                .child(snippet),
        )
        .child(
            div()
                .text_size(px(11.0))
                .text_color(rgb(crate::theme::muted()))
                .child("默认只读工具；可撤销的写工具留在 CLI 的 --write 开关后面。"),
        )
        .into_any_element()
}

/// The AI sidebar: message list, input bar, status line.
fn ai_pane(state: &crate::workspace::AiState, workspace: Entity<Workspace>) -> AnyElement {
    use crate::workspace::AiRole;
    if let Some(draft) = state.draft.clone() {
        return ai_settings_pane(&draft, state.focus_field, state.focus.clone(), workspace);
    }
    let analyze = workspace.clone();
    let fresh = workspace.clone();
    let attach = workspace.clone();
    let attach_on = state.attach_selection;
    let toolbar = div()
        .flex()
        .items_center()
        .gap_2()
        .text_size(px(11.0))
        .child(
            div()
                .id("ai-analyze")
                .test_support()
                .px_2()
                .h(px(20.0))
                .flex()
                .items_center()
                .rounded_sm()
                .bg(rgb(crate::theme::surface_2()))
                .cursor_pointer()
                .child("分析")
                .on_click(move |_e, _w, cx: &mut gpui_kit::App| {
                    analyze.update(cx, |workspace, cx| workspace.ai_analyze(cx));
                }),
        )
        .child(
            div()
                .id("ai-new-chat")
                .test_support()
                .px_2()
                .h(px(20.0))
                .flex()
                .items_center()
                .rounded_sm()
                .bg(rgb(crate::theme::surface_2()))
                .cursor_pointer()
                .child("新对话")
                .on_click(move |_e, _w, cx: &mut gpui_kit::App| {
                    fresh.update(cx, |workspace, cx| workspace.ai_new_chat(cx));
                }),
        )
        .child(
            div()
                .id("ai-attach")
                .test_support()
                .px_1()
                .cursor_pointer()
                .text_color(rgb(crate::theme::muted()))
                .child(if attach_on {
                    "☑ 附带选中内容"
                } else {
                    "☐ 附带选中内容"
                })
                .on_click(move |_e, _w, cx: &mut gpui_kit::App| {
                    attach.update(cx, |workspace, cx| {
                        workspace.ai.attach_selection = !workspace.ai.attach_selection;
                        cx.notify();
                    });
                }),
        );
    let mut list = div()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .flex()
        .flex_col()
        .gap_1();
    let start = state.messages.len().saturating_sub(14);
    if state.messages.is_empty() {
        list = list.child(
            div()
                .text_size(px(11.5))
                .text_color(rgb(crate::theme::muted()))
                .child("问这个二进制里的问题，例如「这个函数在做什么」。"),
        );
    }
    for message in &state.messages[start..] {
        let (label, color) = match message.role {
            AiRole::User => ("你", 0x40cde0),
            AiRole::Assistant => ("AI", 0xd4d4d4),
            AiRole::Tool => ("工具", 0x98a2b3),
            AiRole::System => ("错误", 0xf87171),
        };
        list = list.child(
            div()
                .flex()
                .gap_2()
                .text_size(px(11.5))
                .child(div().w(px(28.0)).text_color(rgb(color)).child(label))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(rgb(color))
                        .child(message.text.clone()),
                ),
        );
    }

    let focus = state.focus.clone();
    let input_ws = workspace.clone();
    let key_ws = workspace.clone();
    let busy = state.busy;
    div()
        .size_full()
        .min_w_0()
        .overflow_hidden()
        .flex()
        .flex_col()
        .gap_2()
        .p_2()
        .text_size(px(11.5))
        .child(
            div()
                .text_color(rgb(crate::theme::muted()))
                .child(state.status.clone()),
        )
        .child(toolbar)
        .child(list)
        .child(
            div()
                .id("ai-input")
                .test_support()
                .track_focus(&focus)
                .h(px(26.0))
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .bg(rgb(crate::theme::surface_1()))
                .border_1()
                .border_color(rgb(crate::theme::border_strong()))
                .rounded_sm()
                .font_family("Consolas")
                .text_color(rgb(crate::theme::text()))
                .cursor_text()
                .on_mouse_down(gpui_kit::MouseButton::Left, move |_e, window, cx| {
                    window.focus(&focus, cx);
                })
                .on_key_down(
                    move |event: &gpui_kit::KeyDownEvent, _window, cx: &mut gpui_kit::App| {
                        match event.keystroke.key.as_str() {
                            "enter" => {
                                input_ws.update(cx, |workspace, cx| workspace.ai_ask(cx));
                            }
                            "backspace" => {
                                key_ws.update(cx, |workspace, cx| {
                                    workspace.ai.input.pop();
                                    cx.notify();
                                });
                            }
                            "escape" => {
                                key_ws.update(cx, |workspace, cx| {
                                    workspace.ai.input.clear();
                                    cx.notify();
                                });
                            }
                            _ => {
                                let typed = event
                                    .keystroke
                                    .key_char
                                    .clone()
                                    .unwrap_or_else(|| event.keystroke.key.clone());
                                if typed.chars().count() == 1 {
                                    key_ws.update(cx, |workspace, cx| {
                                        workspace.ai.input.push_str(&typed);
                                        cx.notify();
                                    });
                                }
                            }
                        }
                    },
                )
                .child(div().text_color(rgb(crate::theme::muted())).child(">"))
                .child(
                    div()
                        .flex_1()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .child(format!("{}{}", state.input, if busy { "" } else { "|" })),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgb(crate::theme::muted()))
                        .child(if busy {
                            "运行中…"
                        } else {
                            "Enter 提问 · Esc 清空"
                        }),
                ),
        )
        .into_any_element()
}

/// Read the shared language cell (0 = zh, 1 = en).
fn lang_of(cell: &std::sync::Arc<std::sync::atomic::AtomicU8>) -> crate::i18n::Lang {
    crate::i18n::Lang::from_u8(cell.load(std::sync::atomic::Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;
    use gpui_kit::test::TestWindowExt;
    use std::sync::atomic::Ordering;

    #[gpui_kit::test]
    fn pane_label_follows_the_language_cell(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::demo));
        let pane =
            cx.update(|cx| cx.new(|cx| PaneView::new(Pane::Functions, workspace.clone(), cx)));
        assert_eq!(pane.read_with(cx, |view, _| view.panel_name()), "函数");
        workspace.update(cx, |workspace, _| {
            workspace
                .lang_cell
                .store(crate::i18n::Lang::En.code_u8(), Ordering::Relaxed);
        });
        assert_eq!(pane.read_with(cx, |view, _| view.panel_name()), "Functions");
        workspace.update(cx, |workspace, _| {
            workspace
                .lang_cell
                .store(crate::i18n::Lang::Zh.code_u8(), Ordering::Relaxed);
        });
        assert_eq!(pane.read_with(cx, |view, _| view.panel_name()), "函数");
    }

    #[test]
    fn pane_names_are_unique_in_both_languages() {
        use std::collections::HashSet;
        let mut zh = HashSet::new();
        let mut en = HashSet::new();
        let mut keys = HashSet::new();
        for pane in Pane::all().iter().copied().chain([Pane::Ai, Pane::Mcp]) {
            assert!(
                zh.insert(pane.title(crate::i18n::Lang::Zh)),
                "duplicate zh name"
            );
            assert!(
                en.insert(pane.title(crate::i18n::Lang::En)),
                "duplicate en name"
            );
            assert!(keys.insert(pane.key()), "duplicate key");
        }
    }

    fn sample_strings() -> Arc<Vec<StringRow>> {
        Arc::new(vec![
            StringRow {
                addr: 0x1_4000_2000,
                segment: ".rdata".to_owned(),
                len: 0x14,
                enc: 0,
                text: "hello".to_owned(),
            },
            StringRow {
                addr: 0x1_4000_2020,
                segment: "HEADER".to_owned(),
                len: 0x2C,
                enc: recraft_analysis::STRING_ENC_UTF16LE,
                text: "%s(%d)".to_owned(),
            },
        ])
    }

    /// Opens a window that renders one PaneView, the way the dock hosts it.
    fn open_pane(
        cx: &mut TestAppContext,
        workspace: Entity<Workspace>,
        pane: Pane,
    ) -> (
        gpui_kit::WindowHandle<gpui_kit::base::Root>,
        Entity<PaneView>,
    ) {
        let view = cx.update(|cx| cx.new(|cx| PaneView::new(pane, workspace, cx)));
        let handle = cx.update(|cx| {
            let bounds = gpui_kit::Bounds {
                origin: Default::default(),
                size: gpui_kit::size(px(900.0), px(600.0)),
            };
            let (window, _content) = gpui_kit::open_window(
                gpui_kit::WindowOptions {
                    window_bounds: Some(gpui_kit::WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |_window, _cx| view.clone(),
            )
            .expect("open test window");
            window.downcast::<gpui_kit::base::Root>().expect("Root")
        });
        (handle, view)
    }

    #[test]
    fn string_rows_spell_idas_columns() {
        let rows = sample_strings();
        assert_eq!(rows[0].address_text(), ".rdata:0000000140002000");
        assert_eq!(rows[0].encoding_text(), "C");
        assert_eq!(rows[1].address_text(), "HEADER:0000000140002020");
        assert_eq!(rows[1].encoding_text(), "C16");
        let bare = StringRow {
            segment: String::new(),
            ..rows[0].clone()
        };
        assert_eq!(bare.address_text(), "0000000140002000");
    }

    #[gpui_kit::test]
    fn strings_pane_aligns_columns_and_rows_are_clickable(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::demo));
        let rows = sample_strings();
        cx.update(|cx| {
            workspace.update(cx, |workspace, _| {
                workspace.strings_rows = rows.clone();
            })
        });
        let (handle, _pane) = open_pane(cx, workspace.clone(), Pane::Strings);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let bounds = |id: (&'static str, usize)| window.find(id).bounds();
            let addr = bounds(("string-addr", 0));
            let len = bounds(("string-len", 0));
            let kind = bounds(("string-kind", 0));
            let text = bounds(("string-text", 0));
            assert!(
                addr.origin.x < len.origin.x && len.origin.x < kind.origin.x,
                "IDA's columns run address, length, type: {addr:?} {len:?} {kind:?}"
            );
            assert!(
                kind.origin.x + kind.size.width <= text.origin.x,
                "the literal follows the type column: {kind:?} {text:?}"
            );
            assert!(
                text.origin.x + text.size.width <= 900.0.into(),
                "the literal must stay inside the pane: {text:?}"
            );
            assert!(
                text.size.width > px(100.0),
                "the literal column keeps the remaining width: {text:?}"
            );
            // A click selects the row; a double click opens it in the listing.
            window.click(("string-row", 1usize), cx);
            assert_eq!(workspace.read(cx).strings_selected, Some(0x1_4000_2020));
            window.double_click(("string-row", 0usize), cx);
            assert_eq!(workspace.read(cx).strings_selected, Some(0x1_4000_2000));
            assert_eq!(
                workspace.read(cx).focus_request,
                Some(Pane::View),
                "double-clicking a string raises the listing tab"
            );
            // The filter narrows the list to the matching literal.
            workspace.update(cx, |workspace, cx| {
                workspace.set_filter("pane_strings", "hello".to_owned());
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.try_find(("string-row", 0usize)).is_some());
            assert!(
                window.try_find(("string-row", 1usize)).is_none(),
                "the filtered-out row must not paint"
            );
        })
        .unwrap();
    }
}

/// The AI setup form: endpoint / model / key env / key, plus save and cancel.
fn ai_settings_pane(
    draft: &crate::workspace::AiSettingsDraft,
    focus_index: usize,
    focus: gpui_kit::FocusHandle,
    workspace: Entity<Workspace>,
) -> AnyElement {
    let rows = [
        ("端点", draft.endpoint.clone()),
        ("模型", draft.model.clone()),
        ("密钥变量", draft.api_key_env.clone()),
        (
            "密钥",
            if draft.api_key.is_empty() {
                "（未设置）".to_owned()
            } else {
                "********".to_owned()
            },
        ),
    ];
    let keys = workspace.clone();
    let mut body = div()
        .size_full()
        .min_w_0()
        .p_2()
        .flex()
        .flex_col()
        .gap_1()
        .text_size(px(11.5))
        .bg(rgb(crate::theme::surface_1()))
        .track_focus(&focus)
        .on_mouse_down(gpui_kit::MouseButton::Left, {
            let focus = focus.clone();
            move |_event, window, cx| window.focus(&focus, cx)
        })
        .on_key_down(
            move |event: &gpui_kit::KeyDownEvent, _window, cx: &mut gpui_kit::App| match event
                .keystroke
                .key
                .as_str()
            {
                "escape" => {
                    keys.update(cx, |workspace, cx| {
                        workspace.ai.draft = None;
                        cx.notify();
                    });
                }
                "enter" => {
                    keys.update(cx, |workspace, cx| workspace.save_ai_settings(cx));
                }
                "tab" => {
                    keys.update(cx, |workspace, cx| {
                        workspace.ai.focus_field = (workspace.ai.focus_field + 1) % 4;
                        cx.notify();
                    });
                }
                "backspace" => {
                    keys.update(cx, |workspace, cx| {
                        let field = workspace.ai.focus_field;
                        if let Some(draft) = workspace.ai.draft.as_mut() {
                            crate::workspace::edit_draft_field(draft, field, None, true);
                        }
                        cx.notify();
                    });
                }
                _ => {
                    let typed = event
                        .keystroke
                        .key_char
                        .clone()
                        .unwrap_or_else(|| event.keystroke.key.clone());
                    if typed.chars().count() == 1 {
                        keys.update(cx, |workspace, cx| {
                            let field = workspace.ai.focus_field;
                            if let Some(draft) = workspace.ai.draft.as_mut() {
                                crate::workspace::edit_draft_field(
                                    draft,
                                    field,
                                    Some(&typed),
                                    false,
                                );
                            }
                            cx.notify();
                        });
                    }
                }
            },
        );
    body = body.child(
        div()
            .text_color(rgb(crate::theme::muted()))
            .child("AI 设置（写入 ai-settings.json）"),
    );
    for (index, (label, value)) in rows.iter().enumerate() {
        let active = index == focus_index;
        body = body.child(
            div()
                .id(("ai-field", index))
                .test_support()
                .h(px(22.0))
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .bg(rgb(if active {
                    crate::theme::surface_2()
                } else {
                    crate::theme::surface_1()
                }))
                .text_color(rgb(if active {
                    crate::theme::accent()
                } else {
                    crate::theme::text()
                }))
                .cursor_pointer()
                .child(div().w(px(64.0)).child(*label))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .child(value.clone()),
                ),
        );
    }
    let save = workspace.clone();
    let cancel = workspace.clone();
    let focus_ws = workspace.clone();
    body = body
        .child(
            div()
                .flex()
                .gap_2()
                .child(
                    div()
                        .id("ai-settings-save")
                        .test_support()
                        .px_3()
                        .h(px(24.0))
                        .flex()
                        .items_center()
                        .rounded_sm()
                        .bg(rgb(crate::theme::accent()))
                        .text_color(rgb(crate::theme::surface_1()))
                        .cursor_pointer()
                        .child("保存")
                        .on_click(move |_e, _w, cx: &mut gpui_kit::App| {
                            save.update(cx, |workspace, cx| workspace.save_ai_settings(cx));
                        }),
                )
                .child(
                    div()
                        .id("ai-settings-cancel")
                        .test_support()
                        .px_3()
                        .h(px(24.0))
                        .flex()
                        .items_center()
                        .rounded_sm()
                        .bg(rgb(crate::theme::surface_2()))
                        .text_color(rgb(crate::theme::muted()))
                        .cursor_pointer()
                        .child("取消")
                        .on_click(move |_e, _w, cx: &mut gpui_kit::App| {
                            cancel.update(cx, |workspace, cx| {
                                workspace.ai.draft = None;
                                cx.notify();
                            });
                        }),
                ),
        )
        .child(
            div()
                .text_size(px(10.5))
                .text_color(rgb(crate::theme::muted()))
                .child("Tab 切换字段 · 直接键入修改 · Esc 取消"),
        );
    let _ = focus_ws;
    body.into_any_element()
}

/// The struct-creation form (name, size, then fields one at a time).
fn struct_form(
    draft: &crate::workspace::StructDraft,
    focus: gpui_kit::FocusHandle,
    workspace: Entity<Workspace>,
) -> AnyElement {
    let slots = [
        ("名字", draft.name.clone()),
        ("大小", draft.size.clone()),
        ("偏移", draft.field_offset.clone()),
        ("类型", draft.field_kind.clone()),
        ("字段名", draft.field_name.clone()),
    ];
    let keys = workspace.clone();
    let mut body = div()
        .size_full()
        .min_w_0()
        .p_2()
        .flex()
        .flex_col()
        .gap_1()
        .text_size(px(11.5))
        .bg(rgb(crate::theme::surface_1()))
        .track_focus(&focus)
        .on_mouse_down(gpui_kit::MouseButton::Left, {
            let focus = focus.clone();
            move |_event, window, cx| window.focus(&focus, cx)
        })
        .on_key_down(
            move |event: &gpui_kit::KeyDownEvent, _window, cx: &mut gpui_kit::App| match event
                .keystroke
                .key
                .as_str()
            {
                "escape" => {
                    keys.update(cx, |workspace, cx| {
                        workspace.struct_draft = None;
                        cx.notify();
                    });
                }
                "enter" => {
                    keys.update(cx, |workspace, cx| workspace.save_struct_form(cx));
                }
                "tab" => {
                    keys.update(cx, |workspace, cx| {
                        if let Some(draft) = workspace.struct_draft.as_mut() {
                            draft.focus = (draft.focus + 1) % 5;
                        }
                        cx.notify();
                    });
                }
                "backspace" => {
                    keys.update(cx, |workspace, cx| {
                        if let Some(draft) = workspace.struct_draft.as_mut() {
                            crate::workspace::edit_struct_field(draft, None, true);
                        }
                        cx.notify();
                    });
                }
                _ => {
                    let typed = event
                        .keystroke
                        .key_char
                        .clone()
                        .unwrap_or_else(|| event.keystroke.key.clone());
                    if typed.chars().count() == 1 {
                        keys.update(cx, |workspace, cx| {
                            if let Some(draft) = workspace.struct_draft.as_mut() {
                                crate::workspace::edit_struct_field(draft, Some(&typed), false);
                            }
                            cx.notify();
                        });
                    }
                }
            },
        )
        .child(
            div()
                .text_color(rgb(crate::theme::muted()))
                .child("新建结构体（Enter 保存 · Esc 取消 · Tab 切换）"),
        );
    for (index, (label, value)) in slots.iter().enumerate() {
        let active = index == draft.focus;
        body = body.child(
            div()
                .id(("struct-field", index))
                .test_support()
                .h(px(22.0))
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .bg(rgb(if active {
                    crate::theme::surface_2()
                } else {
                    crate::theme::surface_1()
                }))
                .text_color(rgb(if active {
                    crate::theme::accent()
                } else {
                    crate::theme::text()
                }))
                .child(div().w(px(56.0)).child(*label))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .child(value.clone()),
                ),
        );
    }
    for field in &draft.fields {
        body = body.child(
            div()
                .px_2()
                .text_color(rgb(crate::theme::muted()))
                .child(format!(
                    "+0x{:X} {} {}",
                    field.offset, field.kind, field.name
                )),
        );
    }
    let add = workspace.clone();
    let save = workspace.clone();
    body.child(
        div()
            .flex()
            .gap_2()
            .child(
                div()
                    .id("struct-add-field")
                    .test_support()
                    .px_2()
                    .h(px(24.0))
                    .flex()
                    .items_center()
                    .rounded_sm()
                    .bg(rgb(crate::theme::surface_2()))
                    .cursor_pointer()
                    .child("添加字段")
                    .on_click(move |_e, _w, cx: &mut gpui_kit::App| {
                        add.update(cx, |workspace, cx| {
                            if let Some(draft) = workspace.struct_draft.as_mut() {
                                if let Err(error) = draft.push_field() {
                                    workspace.push_log(format!("字段未添加：{error}"));
                                }
                            }
                            cx.notify();
                        });
                    }),
            )
            .child(
                div()
                    .id("struct-save")
                    .test_support()
                    .px_3()
                    .h(px(24.0))
                    .flex()
                    .items_center()
                    .rounded_sm()
                    .bg(rgb(crate::theme::accent()))
                    .text_color(rgb(crate::theme::surface_1()))
                    .cursor_pointer()
                    .child("保存")
                    .on_click(move |_e, _w, cx: &mut gpui_kit::App| {
                        save.update(cx, |workspace, cx| workspace.save_struct_form(cx));
                    }),
            ),
    )
    .into_any_element()
}

/// Row count shown in a list's filter bar: filtered rows out of the loaded total.
pub(crate) fn show_count(shown: usize, total: usize) -> String {
    if shown == total {
        format!("共 {total} 条")
    } else {
        format!("{shown} / {total} 条")
    }
}
