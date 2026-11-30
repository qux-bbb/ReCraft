// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Application shell: menu bar, dock workspace, status bar (ADR-016).

use gpui_kit::component::dock::{DockArea, DockLayout, DockSkin, PanelStyle};
use gpui_kit::prelude::*;
use gpui_kit::{Context, Entity, IntoElement, Render, TestSupportExt, Window, div, px, rgb};

use crate::panes::{Pane, PaneView};
use crate::workspace::Workspace;

use crate::theme::{ACCENT, BORDER, MUTED, SURFACE_0, SURFACE_1, TEXT};

pub struct Shell {
    area: Entity<DockArea>,
    workspace: Entity<Workspace>,
    #[allow(dead_code)] // used by the pane toggles in the next commit
    panes: Vec<(Pane, Entity<PaneView>)>,
    frames: usize,
    saved: (f32, f32),
    lang: crate::i18n::Lang,
}

impl Shell {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (area, skin) = DockSkin::dock_area("recraft-workspace", None, window, cx);
        skin.set_panel_style(PanelStyle::TabBar, cx);

        // S3: the workspace owns the session; the default pane is its listing.
        let workspace = match std::env::args().nth(1) {
            Some(path) => {
                let path = std::path::PathBuf::from(path);
                cx.new(|cx| Workspace::open(&path, cx))
            }
            None => cx.new(Workspace::demo),
        };

        let mut panes = Vec::new();
        let mut make = |pane: Pane, workspace: Entity<Workspace>, cx: &mut Context<Self>| {
            let entity = cx.new(|cx| PaneView::new(pane, workspace, cx));
            panes.push((pane, entity.clone()));
            entity
        };

        let view = make(Pane::View, workspace.clone(), cx);
        let graph = make(Pane::GraphOverview, workspace.clone(), cx);
        let pseudo = make(Pane::Pseudo, workspace.clone(), cx);
        let hex = make(Pane::Hex, workspace.clone(), cx);
        let functions = make(Pane::Functions, workspace.clone(), cx);
        let strings = make(Pane::Strings, workspace.clone(), cx);
        let structs = make(Pane::Structs, workspace.clone(), cx);
        let imports = make(Pane::Imports, workspace.clone(), cx);
        let exports = make(Pane::Exports, workspace.clone(), cx);
        let names = make(Pane::Names, workspace.clone(), cx);
        let segments = make(Pane::Segments, workspace.clone(), cx);
        let output = make(Pane::Output, workspace.clone(), cx);
        let mcp = make(Pane::Mcp, workspace.clone(), cx);
        let ai = make(Pane::Ai, workspace.clone(), cx);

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
        // Screenshot hook: open with the graph tab active.
        let graph_first = std::env::var("RECRAFT_GPUI_GRAPH").is_ok();
        let center_tabs = if graph_first {
            DockLayout::tabs().panel(view).panel(graph).active_index(1)
        } else {
            DockLayout::tabs().panel(view).panel(graph)
        };
        let center = DockLayout::v_split()
            .child(center_tabs, None)
            .child(DockLayout::tabs().panel(output), Some(px(180.0)));
        let right = DockLayout::v_split()
            .child(
                if std::env::var("RECRAFT_GPUI_AI").is_ok() {
                    DockLayout::tabs().panel(pseudo).panel(ai).active_index(1)
                } else {
                    DockLayout::tabs().panel(pseudo).panel(ai)
                },
                None,
            )
            .child(
                if std::env::var("RECRAFT_GPUI_MCP").is_ok() {
                    DockLayout::tabs().panel(hex).panel(mcp).active_index(1)
                } else {
                    DockLayout::tabs().panel(hex).panel(mcp)
                },
                Some(px(200.0)),
            );

        let layout = DockLayout::h_split()
            .child(left, Some(px(300.0)))
            .child(center, None)
            .child(right, Some(px(420.0)));

        area.update(cx, |area, cx| area.set_center(layout, window, cx));

        Self {
            area,
            workspace,
            panes,
            frames: 0,
            saved: (0.0, 0.0),
            lang: crate::i18n::Lang::from_code(&crate::persist::load().lang.unwrap_or_default()),
        }
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.frames += 1;

        // Remember the window size (and graph zoom) across launches.
        let bounds = window.bounds();
        let width = bounds.size.width.as_f32();
        let height = bounds.size.height.as_f32();
        if (width - self.saved.0).abs() > 2.0 || (height - self.saved.1).abs() > 2.0 {
            self.saved = (width, height);
            let zoom = self.workspace.read(cx).graph_view.zoom;
            crate::persist::save(&crate::persist::AppState {
                width,
                height,
                graph_zoom: zoom,
                last_project: self.workspace.read(cx).last_project.clone(),
                lang: Some(self.lang.code().to_owned()),
            });
        }

        self.workspace
            .update(cx, |workspace, cx| workspace.poll_ai(cx));

        // Commands the listing view raised (X / Ctrl+J / follow) need the session.
        self.workspace
            .update(cx, |workspace, cx| workspace.handle_commands(cx));

        // Paging: the listing asks for the next page by setting `want_more`; only the
        // workspace can fetch it.
        let want_more = self.workspace.read(cx).disasm.read(cx).want_more();
        if want_more {
            self.workspace
                .update(cx, |workspace, cx| workspace.extend(cx));
        }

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

        let status = self.workspace.read(cx).status.clone();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(SURFACE_0))
            .text_color(rgb(TEXT))
            .child(self.menu_bar(cx))
            .child(div().flex_1().min_h_0().child(self.area.clone()))
            .child(self.status_bar(status))
    }
}

impl Shell {
    /// Menu bar plus the 中/EN language toggle (the rest of the menus are still
    /// labels; the command palette carries the actions).
    fn menu_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = self.lang;
        let toggle = crate::i18n::pick(lang, "EN", "中");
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
                crate::i18n::menus(lang).map(|label| div().child(label).text_color(rgb(TEXT))),
            )
            .child(
                div()
                    .id("lang-toggle")
                    .test_support()
                    .ml_auto()
                    .px_2()
                    .rounded_sm()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_color(rgb(ACCENT))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _e, _window, cx| {
                        this.lang = this.lang.other();
                        let zoom = this.workspace.read(cx).graph_view.zoom;
                        let (width, height) = this.saved;
                        crate::persist::save(&crate::persist::AppState {
                            width,
                            height,
                            graph_zoom: zoom,
                            last_project: this.workspace.read(cx).last_project.clone(),
                            lang: Some(this.lang.code().to_owned()),
                        });
                        cx.notify();
                    }))
                    .child(toggle),
            )
    }

    fn status_bar(&self, source: String) -> impl IntoElement {
        let lang = self.lang;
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
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(
                        div()
                            .text_color(rgb(ACCENT))
                            .child(crate::i18n::pick(lang, "就绪", "Ready")),
                    )
                    .child(div().child(source)),
            )
            .child(div().child(crate::i18n::pick(
                lang,
                "ReCraft · gpui-kit 预览",
                "ReCraft · gpui-kit preview",
            )))
    }
}
