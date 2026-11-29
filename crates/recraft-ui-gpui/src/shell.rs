// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Application shell: menu bar, dock workspace, status bar (ADR-016).

use gpui_kit::component::dock::{DockArea, DockLayout, DockSkin, PanelStyle};
use gpui_kit::prelude::*;
use gpui_kit::{Context, Entity, IntoElement, Render, Window, div, px, rgb};

use crate::disasm::{DisasmView, Item, demo_items, items_from_lines};
use crate::panes::{Pane, PaneView};

const SURFACE_0: u32 = 0x0e1013;
const SURFACE_1: u32 = 0x14171b;
const BORDER: u32 = 0x262b33;
const TEXT: u32 = 0xe4e7eb;
const MUTED: u32 = 0x98a2b3;
const ACCENT: u32 = 0x40cde0;

pub struct Shell {
    area: Entity<DockArea>,
    #[allow(dead_code)] // used by the pane toggles in the next commit
    panes: Vec<(Pane, Entity<PaneView>)>,
    frames: usize,
}

impl Shell {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (area, skin) = DockSkin::dock_area("recraft-workspace", None, window, cx);
        skin.set_panel_style(PanelStyle::TabBar, cx);

        // S2: the disassembly view is the only pane with real content so far.
        let (items, status) = match std::env::args().nth(1) {
            Some(path) => load_listing(std::path::Path::new(&path)),
            None => (
                demo_items(),
                "示例数据（传 <项目.rcraft> 打开真实工程）".to_owned(),
            ),
        };
        let disasm = cx.new(|cx| DisasmView::new(items, status, cx));

        let mut panes = Vec::new();
        let mut make = |pane: Pane, disasm: Entity<DisasmView>, cx: &mut Context<Self>| {
            let entity = cx.new(|cx| PaneView::new(pane, disasm, cx));
            panes.push((pane, entity.clone()));
            entity
        };

        let view = make(Pane::View, disasm.clone(), cx);
        let graph = make(Pane::GraphOverview, disasm.clone(), cx);
        let pseudo = make(Pane::Pseudo, disasm.clone(), cx);
        let hex = make(Pane::Hex, disasm.clone(), cx);
        let functions = make(Pane::Functions, disasm.clone(), cx);
        let strings = make(Pane::Strings, disasm.clone(), cx);
        let structs = make(Pane::Structs, disasm.clone(), cx);
        let imports = make(Pane::Imports, disasm.clone(), cx);
        let exports = make(Pane::Exports, disasm.clone(), cx);
        let names = make(Pane::Names, disasm.clone(), cx);
        let segments = make(Pane::Segments, disasm.clone(), cx);
        let output = make(Pane::Output, disasm.clone(), cx);

        // IDA-like default workspace: tool column left, documents centre with the
        // output pane underneath, decompiler and hex on the right.
        let left = DockLayout::v_split()
            .child(DockLayout::tabs().panel(functions), Some(px(320.0)))
            .child(
                DockLayout::tabs()
                    .panel(strings)
                    .panel(structs)
                    .panel(imports)
                    .panel(exports)
                    .panel(names)
                    .panel(segments),
                None,
            );
        let center = DockLayout::v_split()
            .child(DockLayout::tabs().panel(view).panel(graph), None)
            .child(DockLayout::tabs().panel(output), Some(px(180.0)));
        let right = DockLayout::v_split()
            .child(DockLayout::tabs().panel(pseudo), None)
            .child(DockLayout::tabs().panel(hex), Some(px(260.0)));

        let layout = DockLayout::h_split()
            .child(left, Some(px(300.0)))
            .child(center, None)
            .child(right, Some(px(420.0)));

        area.update(cx, |area, cx| area.set_center(layout, window, cx));

        Self {
            area,
            panes,
            frames: 0,
        }
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.frames += 1;
        // Verification hook: `RECRAFT_GPUI_SHOT=<png>` renders the shell, saves the
        // frame through the renderer (PrintWindow cannot read a DirectX surface) and
        // exits. test-support is on, so `render_to_image` exists.
        if let Ok(path) = std::env::var("RECRAFT_GPUI_SHOT") {
            if self.frames >= 6 {
                match window.render_to_image() {
                    Ok(img) => {
                        println!("shot: {}x{} -> {path}", img.width(), img.height());
                        let _ = img.save(&path);
                    }
                    Err(e) => println!("shot failed: {e:#}"),
                }
                std::process::exit(0);
            }
            window.request_animation_frame();
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(SURFACE_0))
            .text_color(rgb(TEXT))
            .child(menu_bar())
            .child(div().flex_1().min_h_0().child(self.area.clone()))
            .child(status_bar())
    }
}

fn menu_bar() -> impl IntoElement {
    div()
        .h(px(34.0))
        .flex()
        .items_center()
        .gap_5()
        .px_3()
        .bg(rgb(SURFACE_1))
        .border_b_1()
        .border_color(rgb(BORDER))
        .text_size(px(13.0))
        .children(
            ["文件", "编辑", "视图", "选项", "窗口", "帮助"]
                .map(|label| div().child(label).text_color(rgb(TEXT))),
        )
}

/// Open a project and take the first function's listing rows.
///
/// S2 loads one window of rows on the UI thread; paging and a background load
/// land with the session work in S3.
fn load_listing(path: &std::path::Path) -> (Vec<Item>, String) {
    match recraft_core::Session::open(path) {
        Ok(mut session) => {
            let start = session
                .functions()
                .ok()
                .and_then(|functions| functions.first().map(|function| function.start))
                .unwrap_or_else(|| session.entry_point());
            let hints = recraft_core::ListingHints {
                strings: &[],
                literals: &[],
            };
            match session.listing_rows(start, 4_000, hints) {
                Ok(lines) if !lines.is_empty() => {
                    (items_from_lines(&lines), path.display().to_string())
                }
                Ok(_) => (
                    demo_items(),
                    format!("{}（没有可显示的行）", path.display()),
                ),
                Err(error) => (demo_items(), format!("{}：{error}", path.display())),
            }
        }
        Err(error) => (demo_items(), format!("打开失败：{error}")),
    }
}

fn status_bar() -> impl IntoElement {
    div()
        .h(px(24.0))
        .flex()
        .items_center()
        .justify_between()
        .px_3()
        .bg(rgb(SURFACE_1))
        .border_t_1()
        .border_color(rgb(BORDER))
        .text_size(px(11.5))
        .text_color(rgb(MUTED))
        .child(div().text_color(rgb(ACCENT)).child("就绪"))
        .child(div().child("ReCraft · gpui-kit 预览"))
}
