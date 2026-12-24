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
    App, Bounds, ClipboardItem, Context, Entity, EntityInputHandler, EventEmitter, FocusHandle,
    Focusable, Pixels, Render, TestSupportExt, UTF16Selection, Window, div, rgb,
};

use crate::metrics::px;
use crate::panes::mcp_panel_body;
use crate::port_input::PortInput;
use crate::workspace::Workspace;

/// The MCP server panel, hosted by a second OS window owned by the shell.
pub struct McpPanel {
    workspace: Entity<Workspace>,
    /// Caret, selection, IME preview and undo history for the port field. The
    /// committed digits stay in the workspace (`mcp.port_text`), so the server
    /// and the saved settings always see the same value as this editor.
    port: PortInput,
}

impl McpPanel {
    pub fn new(workspace: Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        // The workspace owns every value the panel shows (server state, port text, token);
        // repaint the window whenever one of them changes.
        cx.observe(&workspace, |_, _, cx| cx.notify()).detach();
        let text = workspace.read(cx).mcp.port_text.clone();
        Self {
            workspace,
            port: PortInput::new(&text),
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
        let text = workspace.read(cx).mcp.port_text.clone();
        self.port = PortInput::new(&text);
        self.workspace = workspace;
        cx.notify();
    }

    /// The committed digits while the port field is editable; `None` while the
    /// standard port is pinned and the field is read-only.
    fn port_base(&self, cx: &App) -> Option<String> {
        let workspace = self.workspace.read(cx);
        (!workspace.mcp.settings.standard_port).then(|| workspace.mcp.port_text.clone())
    }

    /// Pick up an external edit to the digits (tests, the pin toggle, a project
    /// switch) before looking at the selection.
    fn sync_port(&mut self, cx: &App) {
        let text = self.workspace.read(cx).mcp.port_text.clone();
        self.port.sync(&text);
    }

    fn write_port(&mut self, cx: &mut Context<Self>) {
        let proposed = self.port.text().to_owned();
        let workspace = self.workspace.clone();
        workspace.update(cx, |workspace, cx| {
            workspace.mcp_set_port_text(&proposed, cx);
        });
        let actual = self.workspace.read(cx).mcp.port_text.clone();
        if actual != proposed {
            self.port.sync(&actual);
        }
    }

    fn ime_target(&self, window: &Window, cx: &App) -> bool {
        let workspace = self.workspace.read(cx);
        !workspace.mcp.settings.standard_port && workspace.mcp.port_focus.is_focused(window)
    }

    fn replace_port_text(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        composing: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(_base) = self.port_base(cx) else {
            self.port.unmark();
            return;
        };
        self.sync_port(cx);
        let before = self.port.text().to_owned();
        let changed = self.port.replace_range(range, text, composing);
        if self.port.text() != before {
            self.write_port(cx);
        }
        if changed {
            cx.notify();
        }
    }

    /// Keyboard handling for the editable port field. Printable text arrives
    /// through the IME/input handler; this covers caret movement, selection,
    /// deletion, clipboard and undo. Returns whether the chord was consumed.
    pub(crate) fn port_key_down(
        &mut self,
        event: &gpui_kit::KeyDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.port_base(cx).is_none() {
            return false;
        }
        self.sync_port(cx);
        let keystroke = &event.keystroke;
        let command = keystroke.modifiers.control || keystroke.modifiers.platform;
        let shift = keystroke.modifiers.shift;
        let alt = keystroke.modifiers.alt;
        let before = self.port.text().to_owned();
        let handled = match keystroke.key.as_str() {
            "left" => {
                self.port.move_left(shift, command);
                true
            }
            "right" => {
                self.port.move_right(shift, command);
                true
            }
            "home" => {
                self.port.move_home(shift);
                true
            }
            "end" => {
                self.port.move_end(shift);
                true
            }
            "backspace" => {
                self.port.backspace(command);
                true
            }
            "delete" => {
                self.port.delete(command);
                true
            }
            "a" if command && !alt => {
                self.port.select_all();
                true
            }
            "c" if command && !alt => {
                if let Some(text) = self.port.selected_text() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                true
            }
            "x" if command && !alt => {
                if let Some(text) = self.port.cut() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                true
            }
            "v" if command && !alt => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.port.insert(&text);
                }
                true
            }
            "z" if command && !alt => {
                if shift {
                    self.port.redo();
                } else {
                    self.port.undo();
                }
                true
            }
            "y" if command && !alt => {
                self.port.redo();
                true
            }
            _ => false,
        };
        if handled {
            if self.port.text() != before {
                self.write_port(cx);
            }
            cx.notify();
        }
        handled
    }

    pub(crate) fn port_pointer_down(
        &mut self,
        index: usize,
        shift: bool,
        click_count: usize,
        cx: &mut Context<Self>,
    ) {
        if self.port_base(cx).is_none() {
            return;
        }
        self.sync_port(cx);
        if click_count >= 2 {
            self.port.end_drag();
            self.port.select_all();
        } else {
            self.port.place_caret(index, shift, true);
        }
        cx.notify();
    }

    pub(crate) fn port_pointer_move(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.port_base(cx).is_none() {
            return;
        }
        self.sync_port(cx);
        if self.port.drag_to(index) {
            cx.notify();
        }
    }

    pub(crate) fn port_pointer_up(&mut self) {
        self.port.end_drag();
    }
}

impl Render for McpPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let text = self.workspace.read(cx).mcp.port_text.clone();
        self.port.sync(&text);
        if self.port.marked().is_some() && !self.ime_target(window, cx) {
            self.port.unmark();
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
                &self.port,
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
        let _base = self.port_base(cx)?;
        self.sync_port(cx);
        crate::ime::text_for_range(&self.port.view_text(), range, adjusted_range)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let _base = self.port_base(cx)?;
        self.sync_port(cx);
        if let Some(marked) = self.port.marked().filter(|marked| !marked.is_empty()) {
            let end = self.port.selection().caret + marked.encode_utf16().count();
            return Some(UTF16Selection {
                range: end..end,
                reversed: false,
            });
        }
        let selection = self.port.selection();
        Some(UTF16Selection {
            range: selection.anchor.min(selection.caret)..selection.anchor.max(selection.caret),
            reversed: selection.anchor > selection.caret,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        let _base = self.port_base(cx)?;
        let marked = self.port.marked().filter(|marked| !marked.is_empty())?;
        let start = self.port.selection().caret;
        Some(start..start + marked.encode_utf16().count())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.port.unmark() {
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
        self.replace_port_text(range, text, false, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<std::ops::Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace_port_text(range, new_text, true, cx);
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
        let _base = self.port_base(cx)?;
        self.sync_port(cx);
        let view = self.port.view_text();
        let caret = self.port.caret_in_view().min(view.len());
        Some(view[..caret].encode_utf16().count())
    }

    fn accepts_text_input(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.ime_target(window, cx)
    }

    fn text_length_utf16(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> Option<usize> {
        let _base = self.port_base(cx)?;
        self.sync_port(cx);
        Some(self.port.view_text().encode_utf16().count())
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
    use crate::port_input::Selection;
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

            assert!(!workspace.read(cx).mcp.settings.read_only);
            window.click("mcp-read-only", cx);
            assert!(workspace.read(cx).mcp.settings.read_only);
            let snippet = workspace.read(cx).mcp_config_json();
            assert!(snippet.contains("--read-only"), "{snippet}");
            window.click("mcp-auto-start", cx);
            assert!(workspace.read(cx).mcp.settings.auto_start);

            // A rotated token is a fresh 64-hex one, the length the CLI prints.
            let before = workspace.read(cx).mcp.settings.token.clone();
            window.click("mcp-new-token", cx);
            let after = workspace.read(cx).mcp.settings.token.clone();
            assert_ne!(before, after);
            assert_eq!(after.len(), 64);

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
            assert_eq!(panel.read(cx).port.marked(), Some("zhong"));
            assert_eq!(workspace.read(cx).mcp.port_text, "");
            input.commit_text("中文", cx);
            assert_eq!(panel.read(cx).port.marked(), None);
            assert_eq!(
                workspace.read(cx).mcp.port_text,
                "",
                "a non-digit commit leaves the numeric port field empty"
            );
            input.commit_text("9002", cx);
            assert_eq!(workspace.read(cx).mcp.port_text, "9002");
            assert_eq!(workspace.read(cx).mcp.settings.port, 9002);

            // The composition preview now sits at the moved caret, and the
            // ranges the platform sees are UTF-16 offsets over that combined text.
            window.press("home", cx);
            assert_eq!(panel.read(cx).port.selection(), Selection::collapsed(0));
            let bounds = window.find("mcp-port").bounds();
            let mut input = TestInput::new(
                gpui_kit::ElementInputHandler::new(bounds, panel.clone()),
                window,
            );
            input.compose_text(None, "zhong", None, cx);
            assert_eq!(panel.read(cx).port.marked(), Some("zhong"));
            assert_eq!(panel.read(cx).port.view_text(), "zhong9002");
            assert_eq!(workspace.read(cx).mcp.port_text, "9002");
            assert_eq!(input.marked_text_range(cx), Some(0..5));
            assert_eq!(
                input
                    .selected_text_range(cx)
                    .map(|selection| selection.range),
                Some(5..5)
            );
            input.commit_text("1", cx);
            assert_eq!(workspace.read(cx).mcp.port_text, "19002");
            assert_eq!(panel.read(cx).port.marked(), None);
            assert_eq!(panel.read(cx).port.selection(), Selection::collapsed(1));
        })
        .unwrap();
    }

    /// The unpinned field behaves like a single-line editor: arrows move the
    /// caret, typing inserts there, Shift selects, Delete removes at the caret,
    /// and the clipboard and undo shortcuts work.
    #[gpui_kit::test]
    fn the_mcp_port_field_supports_normal_text_editing(cx: &mut TestAppContext) {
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

            window.input("85", cx);
            assert_eq!(workspace.read(cx).mcp.port_text, "85");
            assert_eq!(panel.read(cx).port.selection(), Selection::collapsed(2));

            window.press("left", cx);
            assert_eq!(panel.read(cx).port.selection(), Selection::collapsed(1));
            window.input("7", cx);
            assert_eq!(workspace.read(cx).mcp.port_text, "875");
            assert_eq!(panel.read(cx).port.selection(), Selection::collapsed(2));

            window.press("home", cx);
            window.input("1", cx);
            assert_eq!(workspace.read(cx).mcp.port_text, "1875");
            assert_eq!(panel.read(cx).port.selection(), Selection::collapsed(1));
            window.press("delete", cx);
            assert_eq!(workspace.read(cx).mcp.port_text, "175");
            assert_eq!(panel.read(cx).port.selection(), Selection::collapsed(1));
            window.press("backspace", cx);
            assert_eq!(workspace.read(cx).mcp.port_text, "75");
            assert_eq!(panel.read(cx).port.selection(), Selection::collapsed(0));

            window.press("end", cx);
            window.press("shift-left", cx);
            assert_eq!(
                panel.read(cx).port.selection(),
                Selection {
                    anchor: 2,
                    caret: 1
                }
            );
            window.input("9", cx);
            assert_eq!(workspace.read(cx).mcp.port_text, "79");
            assert_eq!(panel.read(cx).port.selection(), Selection::collapsed(2));

            // Ctrl+A selects all digits; Ctrl+C copies, Ctrl+X cuts.
            window.press("ctrl-a", cx);
            assert_eq!(
                panel.read(cx).port.selection(),
                Selection {
                    anchor: 0,
                    caret: 2
                }
            );
            window.press("ctrl-c", cx);
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("79")
            );
            window.press("ctrl-x", cx);
            assert_eq!(workspace.read(cx).mcp.port_text, "");
            assert_eq!(panel.read(cx).port.selection(), Selection::collapsed(0));
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("79")
            );

            // Ctrl+V filters pasted text to digits; undo and redo cover it.
            cx.write_to_clipboard(ClipboardItem::new_string("12x34".to_owned()));
            window.press("ctrl-v", cx);
            assert_eq!(workspace.read(cx).mcp.port_text, "1234");
            assert_eq!(panel.read(cx).port.selection(), Selection::collapsed(4));
            window.press("ctrl-z", cx);
            assert_eq!(workspace.read(cx).mcp.port_text, "");
            window.press("ctrl-y", cx);
            assert_eq!(workspace.read(cx).mcp.port_text, "1234");

            // Clicking inside the digits puts the caret on the nearest boundary.
            window.click_at("mcp-port", gpui_kit::point(px(20.0), px(11.0)), cx);
            assert_eq!(panel.read(cx).port.selection(), Selection::collapsed(2));

            // A double click selects the whole numeric value.
            window.double_click("mcp-port", cx);
            assert_eq!(
                panel.read(cx).port.selection(),
                Selection {
                    anchor: 0,
                    caret: 4
                }
            );

            // Pinning makes the field read-only again and ignores further edits.
            window.click("mcp-standard-port", cx);
            window.input("8", cx);
            assert!(workspace.read(cx).mcp.settings.standard_port);
            assert_eq!(workspace.read(cx).mcp.port_text, "8765");
        })
        .unwrap();
    }
}
