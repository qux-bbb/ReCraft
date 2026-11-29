// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Dock panes of the gpui-kit UI (ADR-016).
//!
//! Mirrors `crates/recraft-ui`'s `Pane` set one-for-one so the migration can be
//! checked pane by pane: 12 dock tabs plus the AI sidebar, which is a panel
//! toggle rather than a tab. Every pane currently renders a placeholder body —
//! the bodies get ported in the follow-up commits, the ids and titles do not
//! change again.

use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement, Render, Window, div,
    px, rgb,
};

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
    disasm: Entity<crate::disasm::DisasmView>,
    focus: FocusHandle,
}

#[allow(dead_code)]
impl PaneView {
    pub fn new(
        kind: Pane,
        disasm: Entity<crate::disasm::DisasmView>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            kind,
            disasm,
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
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.kind {
            Pane::View => return self.disasm.clone().into_any_element(),
            other => div()
                .size_full()
                .p_4()
                .text_size(px(13.0))
                .text_color(rgb(0x98a2b3))
                .child(format!("{} — gpui 迁移中", other.title()))
                .into_any_element(),
        };
        body
    }
}
