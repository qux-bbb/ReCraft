// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! The MCP panel as its own window, opened from the MCP menu.
//!
//! The server itself belongs to the [`Workspace`] — it keeps listening across projects and
//! can be started from the MCP menu without opening this window. The window is only the
//! panel: its content comes from [`crate::panes::mcp_panel_body`].

use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Bounds, Context, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, Pixels,
    Render, TestSupportExt, UTF16Selection, Window, div, rgb,
};

use crate::metrics::px;
use crate::panes::mcp_panel_body;
use crate::workspace::Workspace;

/// The MCP server panel, hosted by a second OS window owned by the shell.
pub struct McpPanel {
    workspace: Entity<Workspace>,
    /// Uncommitted IME composition shown in the editable port field.
    ime_marked: Option<String>,
}

impl McpPanel {
    pub fn new(workspace: Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        // The workspace owns every value the panel shows (server state, port text, token);
        // repaint the window whenever one of them changes.
        cx.observe(&workspace, |_, _, cx| cx.notify()).detach();
        Self {
            workspace,
            ime_marked: None,
        }
    }

    /// The window title, in the active UI language.
    pub fn title(lang: crate::i18n::Lang) -> &'static str {
        crate::i18n::pick(lang, "MCP 服务器", "MCP server")
    }

    /// Follow a project switch: the shell carries the MCP state into the new workspace and
    /// hands the panel its new owner, so a running server keeps listening.
    pub fn set_workspace(&mut self, workspace: Entity<Workspace>, cx: &mut Context<Self>) {
        if self.workspace == workspace {
            return;
        }
        cx.observe(&workspace, |_, _, cx| cx.notify()).detach();
        self.workspace = workspace;
        self.ime_marked = None;
        cx.notify();
    }

    fn ime_base(&self, cx: &App) -> Option<String> {
        let workspace = self.workspace.read(cx);
        (!workspace.mcp.settings.standard_port).then(|| workspace.mcp.port_text.clone())
    }

    fn ime_text(&self, cx: &App) -> Option<String> {
        let base = self.ime_base(cx)?;
        Some(crate::ime::combined(&base, self.ime_marked.as_deref()))
    }

    fn ime_target(&self, window: &Window, cx: &App) -> bool {
        let workspace = self.workspace.read(cx);
        !workspace.mcp.settings.standard_port && workspace.mcp.port_focus.is_focused(window)
    }

    fn ime_replace(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        composing: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(base) = self.ime_base(cx) else {
            self.ime_marked = None;
            return;
        };
        let mut marked = self.ime_marked.take();
        let new_base = crate::ime::apply(&base, &mut marked, range, text, composing);
        self.ime_marked = marked;
        if new_base != base {
            let workspace = self.workspace.clone();
            workspace.update(cx, |workspace, cx| {
                workspace.mcp_set_port_text(&new_base, cx);
            });
        }
        cx.notify();
    }
}

impl Render for McpPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.ime_marked.is_some() && !self.ime_target(window, cx) {
            self.ime_marked = None;
        }
        let view = cx.entity();
        let workspace = self.workspace.read(cx);
        div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(rgb(crate::theme::surface_1()))
            .child(mcp_panel_body(
                &workspace.mcp,
                workspace.mcp_config_json(),
                workspace.mcp_opencode_command(),
                workspace.lang,
                self.workspace.clone(),
                view,
                self.ime_marked.as_deref(),
            ))
    }
}

impl EntityInputHandler for McpPanel {
    fn text_for_range(
        &mut self,
        range: std::ops::Range<usize>,
        adjusted_range: &mut Option<std::ops::Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let text = self.ime_text(cx)?;
        crate::ime::text_for_range(&text, range, adjusted_range)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let text = self.ime_text(cx)?;
        Some(crate::ime::selection_at_end(&text, None))
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        let base = self.ime_base(cx)?;
        crate::ime::marked_range(&base, self.ime_marked.as_deref())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.ime_marked.take().is_some() {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_replace(range, text, false, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<std::ops::Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_replace(range, new_text, true, cx);
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: std::ops::Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(element_bounds)
    }

    fn character_index_for_point(
        &mut self,
        _point: gpui_kit::Point<Pixels>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.ime_text(cx)?.encode_utf16().count())
    }

    fn accepts_text_input(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.ime_target(window, cx)
    }

    fn text_length_utf16(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> Option<usize> {
        Some(self.ime_text(cx)?.encode_utf16().count())
    }
}

/// Stands in for the old dock tab that saved layouts still name "MCP": the panel moved to
/// its own window, so the tab becomes a one-button launcher instead of the dock's
/// `InvalidPanel`. New layouts never contain it.
pub(crate) struct McpLauncher {
    workspace: Entity<Workspace>,
    focus: FocusHandle,
}

impl McpLauncher {
    fn new(workspace: Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        Self {
            workspace,
            focus: cx.focus_handle(),
        }
    }
}

impl BasePanel for McpLauncher {
    fn panel_name(&self) -> &'static str {
        "MCP"
    }
}

impl Panel for McpLauncher {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        "MCP"
    }
}

impl EventEmitter<PanelEvent> for McpLauncher {}

impl Focusable for McpLauncher {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for McpLauncher {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = self.workspace.read(cx).lang;
        let workspace = self.workspace.clone();
        div()
            .size_full()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .text_size(px(12.0))
            .text_color(rgb(crate::theme::text()))
            .child(crate::i18n::pick(
                lang,
                "MCP 面板现在在独立窗口中打开（菜单 MCP → MCP 服务器…）。",
                "The MCP panel now opens in its own window (menu MCP → MCP server…).",
            ))
            .child(
                div().flex().child(
                    div()
                        .id("mcp-open-window")
                        .test_support()
                        .px_2()
                        .h(px(24.0))
                        .flex()
                        .items_center()
                        .rounded_sm()
                        .bg(rgb(crate::theme::accent()))
                        .text_color(rgb(crate::theme::surface_1()))
                        .cursor_pointer()
                        .child(crate::i18n::pick(
                            lang,
                            "打开 MCP 窗口",
                            "Open the MCP window",
                        ))
                        .on_click(move |_e, _w, cx: &mut App| {
                            workspace.update(cx, |workspace, cx| {
                                workspace.request_mcp_window = true;
                                cx.notify();
                            });
                        }),
                ),
            )
    }
}

/// Register the compatibility launcher under the name old layouts persisted.
pub(crate) fn register_launcher(
    cx: &mut Context<crate::shell::Shell>,
    workspace: Entity<Workspace>,
) {
    gpui_kit::component::dock::register_panel(cx, "MCP", move |_ctx, _window, cx| {
        let entity = cx.new(|cx| McpLauncher::new(workspace.clone(), cx));
        gpui_kit::component::dock::panel_handle(entity)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{Bounds, WindowBounds, WindowOptions, open_window, px, size};

    /// Opens the panel the way the shell does: as the root view of its own window.
    fn open_panel(
        cx: &mut TestAppContext,
        workspace: Entity<Workspace>,
    ) -> (gpui_kit::AnyWindowHandle, Entity<McpPanel>) {
        cx.update(|cx| {
            open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Default::default(),
                        size: size(px(760.0), px(620.0)),
                    })),
                    ..Default::default()
                },
                cx,
                move |_window, cx| cx.new(|cx| McpPanel::new(workspace.clone(), cx)),
            )
            .expect("open the MCP window")
        })
    }

    #[gpui_kit::test]
    fn the_mcp_window_offers_the_server_entry_and_edits_its_settings(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let (handle, _panel) = open_panel(cx, workspace.clone());
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            // The three sections egui's window has are all here: server, client entry, tools.
            assert!(window.try_find("mcp-start").is_some());
            assert!(window.try_find("mcp-port").is_some());
            assert!(window.try_find("mcp-copy-config").is_some());
            assert!(window.try_find("mcp-copy-command").is_some());
            // Every tool gets its own banded row (the list would otherwise run together).
            assert!(window.try_find(("mcp-tool", 0usize)).is_some());
            let last_tool = recraft_mcp::catalog_localized(false, true).len() - 1;
            assert!(window.try_find(("mcp-tool", last_tool)).is_some());
            assert!(workspace.read(cx).mcp.settings.standard_port);

            // Unpinning the standard port hands the field to the user; the text keeps the
            // effective port so the value the server will bind stays visible.
            window.click("mcp-standard-port", cx);
            {
                let state = workspace.read(cx);
                assert!(!state.mcp.settings.standard_port);
                assert_eq!(state.mcp.port_text, "8765");
                assert!(state.settings_dirty, "the shell must persist the change");
            }
            window.render_frame(cx);

            // The transport radio only changes what the printed client entry says.
            window.click("mcp-transport-stdio", cx);
            assert_eq!(
                workspace.read(cx).mcp.settings.transport,
                crate::mcp::Transport::Stdio
            );
            let snippet = workspace.read(cx).mcp_config_json();
            assert!(snippet.contains("\"type\": \"local\""), "{snippet}");
            assert!(snippet.contains("serve-mcp"), "{snippet}");
            window.render_frame(cx);

            window.click("mcp-write", cx);
            assert!(workspace.read(cx).mcp.settings.write);
            window.click("mcp-auto-start", cx);
            assert!(workspace.read(cx).mcp.settings.auto_start);

            // A rotated token is a fresh 40-hex one, the length the CLI prints.
            let before = workspace.read(cx).mcp.settings.token.clone();
            window.click("mcp-new-token", cx);
            let after = workspace.read(cx).mcp.settings.token.clone();
            assert_ne!(before, after);
            assert_eq!(after.len(), 40);

            // The panel is taller than the window; the wheel moves the rest into view.
            let before = window.find("mcp-copy-command").bounds();
            window.scroll(
                "mcp-port",
                gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.0), px(-200.0))),
                cx,
            );
            let after = window.find("mcp-copy-command").bounds();
            assert!(
                after.origin.y < before.origin.y,
                "the panel scrolls: {before:?} -> {after:?}"
            );
        })
        .unwrap();
    }

    /// The unpinned port field takes committed text through the IME handler,
    /// rejects non-digits while keeping a separate composition preview, and
    /// installs its handler from the field's own box.
    #[gpui_kit::test]
    fn the_mcp_port_field_uses_the_ime_handler(cx: &mut TestAppContext) {
        use gpui_kit::test::TestInput;

        cx.update(gpui_kit::init);
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let (handle, panel) = open_panel(cx, workspace.clone());
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("mcp-standard-port", cx);
            workspace.update(cx, |workspace, cx| {
                workspace.mcp.port_text.clear();
                cx.notify();
            });
            window.render_frame(cx);
            window.click("mcp-port", cx);
            assert!(
                workspace.read(cx).mcp.port_focus.is_focused(window),
                "clicking the unpinned port focuses its field"
            );
            window.input("9002", cx);
            assert_eq!(workspace.read(cx).mcp.port_text, "9002");
            assert_eq!(workspace.read(cx).mcp.settings.port, 9002);

            workspace.update(cx, |workspace, cx| {
                workspace.mcp.port_text.clear();
                cx.notify();
            });
            window.render_frame(cx);
            let bounds = window.find("mcp-port").bounds();
            let mut input = TestInput::new(
                gpui_kit::ElementInputHandler::new(bounds, panel.clone()),
                window,
            );
            input.compose_text(None, "zhong", None, cx);
            assert_eq!(panel.read(cx).ime_marked.as_deref(), Some("zhong"));
            assert_eq!(workspace.read(cx).mcp.port_text, "");
            input.commit_text("中文", cx);
            assert_eq!(panel.read(cx).ime_marked, None);
            assert_eq!(
                workspace.read(cx).mcp.port_text,
                "",
                "a non-digit commit leaves the numeric port field empty"
            );
            input.commit_text("9002", cx);
            assert_eq!(workspace.read(cx).mcp.port_text, "9002");
            assert_eq!(workspace.read(cx).mcp.settings.port, 9002);
        })
        .unwrap();
    }
}
