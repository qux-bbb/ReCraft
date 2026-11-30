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
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement, Render,
    TestSupportExt, Window, div, px, rgb, uniform_list,
};

use crate::workspace::Workspace;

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
    Output,
}

// `all`/`key` feed the Views menu and layout persistence in S5.
#[allow(dead_code)]
impl Pane {
    /// Dock order in the default workspace layout, mirroring IDA.
    pub fn all() -> [Pane; 12] {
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
            Pane::Output => "pane_output",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Pane::View => "反汇编",
            Pane::Pseudo => "伪代码",
            Pane::Hex => "十六进制",
            Pane::Functions => "函数",
            Pane::Strings => "字符串",
            Pane::Imports => "导入",
            Pane::Exports => "导出",
            Pane::Names => "名称",
            Pane::Segments => "段",
            Pane::Structs => "结构体",
            Pane::GraphOverview => "图形概览",
            Pane::Output => "输出",
        }
    }
}

pub struct PaneView {
    kind: Pane,
    workspace: Entity<Workspace>,
    focus: FocusHandle,
}

#[allow(dead_code)]
impl PaneView {
    pub fn new(kind: Pane, workspace: Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        Self {
            kind,
            workspace,
            focus: cx.focus_handle(),
        }
    }

    pub fn kind(&self) -> Pane {
        self.kind
    }
}

impl BasePanel for PaneView {
    // The dock renders this string as the tab label *and* uses it as the persisted
    // panel name, so it has to be the display title. `Pane::key()` stays the stable
    // machine id. Known coupling: switching UI language renames saved layouts —
    // tracked as a follow-up (ADR-016 risk 4).
    fn panel_name(&self) -> &'static str {
        self.kind.title()
    }
}

impl Panel for PaneView {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.kind.title()
    }
}

impl EventEmitter<PanelEvent> for PaneView {}

impl Focusable for PaneView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for PaneView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.workspace.read(cx);
        match self.kind {
            Pane::View => workspace.disasm.clone().into_any_element(),
            Pane::Functions => list_pane(
                "list-functions",
                "函数",
                workspace.functions.clone(),
                self.workspace.clone(),
            ),
            Pane::Names => list_pane(
                "list-names",
                "名称",
                workspace.names.clone(),
                self.workspace.clone(),
            ),
            Pane::Strings => list_pane(
                "list-strings",
                "字符串",
                workspace.strings.clone(),
                self.workspace.clone(),
            ),
            Pane::GraphOverview => crate::graph::pane(
                &workspace.graph,
                &workspace.graph_view,
                self.workspace.clone(),
            ),
            Pane::Imports => list_pane(
                "list-imports",
                "导入",
                workspace.imports.clone(),
                self.workspace.clone(),
            ),
            Pane::Exports => list_pane(
                "list-exports",
                "导出",
                workspace.exports.clone(),
                self.workspace.clone(),
            ),
            Pane::Output => text_pane(
                "pane-output-lines",
                "输出",
                workspace.log.clone(),
                self.workspace.clone(),
            ),
            Pane::Segments => list_pane(
                "list-segments",
                "段",
                workspace.segments.clone(),
                self.workspace.clone(),
            ),
            Pane::Pseudo => text_pane(
                "pane-pseudo-lines",
                "伪代码",
                workspace.pseudo.clone(),
                self.workspace.clone(),
            ),
            Pane::Hex => text_pane(
                "pane-hex-lines",
                "十六进制",
                workspace.hex.clone(),
                self.workspace.clone(),
            ),
            other => div()
                .size_full()
                .p_4()
                .text_size(px(13.0))
                .text_color(rgb(0x98a2b3))
                .child(format!("{} — gpui 迁移中", other.title()))
                .into_any_element(),
        }
    }
}

/// A clickable address list (functions, names, strings, segments).
///
/// `uniform_list` is the framework's virtualized list: it only builds the
/// visible rows, so a 3.5k-string sample costs the same as a 20-row one.
fn list_pane(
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
            .text_color(rgb(0x98a2b3))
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
                            .hover(|style| style.bg(rgb(0x1a1e24)))
                            .cursor_pointer()
                            .on_click(move |_, _window, cx| {
                                ws.update(cx, |workspace, cx| {
                                    workspace.jump_to(recraft_common::Address(addr), cx)
                                });
                            })
                            .child(
                                div()
                                    .w(px(150.0))
                                    .flex_none()
                                    .text_color(rgb(0x7f7f7f))
                                    .child(format!("{addr:016X}")),
                            )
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
            .text_color(rgb(0x98a2b3))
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
                            .hover(|style| style.bg(rgb(0x1a1e24)))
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
