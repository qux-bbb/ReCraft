// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Application shell: menu bar, dock workspace, status bar (ADR-016).

use gpui_kit::component::dock::{DockArea, DockLayout, DockSkin, PanelStyle};
use gpui_kit::prelude::*;
use gpui_kit::{
    Context, Entity, IntoElement, Render, Window, div, px, rgb,
};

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

        let mut panes = Vec::new();
        let mut make = |pane: Pane, cx: &mut Context<Self>| {
            let entity = cx.new(|cx| PaneView::new(pane, cx));
            panes.push((pane, entity.clone()));
            entity
        };

        let view = make(Pane::View, cx);
        let graph = make(Pane::GraphOverview, cx);
        let pseudo = make(Pane::Pseudo, cx);
        let hex = make(Pane::Hex, cx);
        let functions = make(Pane::Functions, cx);
        let strings = make(Pane::Strings, cx);
        let structs = make(Pane::Structs, cx);
        let imports = make(Pane::Imports, cx);
        let exports = make(Pane::Exports, cx);
        let names = make(Pane::Names, cx);
        let segments = make(Pane::Segments, cx);
        let output = make(Pane::Output, cx);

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

        Self { area, panes, frames: 0 }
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
