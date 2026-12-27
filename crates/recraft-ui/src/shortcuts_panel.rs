// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! The keyboard-shortcut settings window, opened from Options → Keyboard shortcuts
//! (or its configurable shortcut). Every configurable action is listed once, grouped
//! by where it applies. Clicking a binding records the next key chord; conflicts with
//! another action in an overlapping context are rejected with the conflicting action's
//! name. Changes are applied live through the workspace's shared bindings and persisted
//! by the shell in `gpui-state.json`.

use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::*;
use gpui_kit::{
    Context, Entity, FocusHandle, IntoElement, KeyDownEvent, Render, TestSupportExt, Window, div,
    rgb,
};

use crate::i18n::{Lang, pick, pick_owned};
use crate::metrics::px;
use crate::shortcuts::{KeyChord, SHORTCUTS, ShortcutAction, ShortcutGroup};
use crate::workspace::Workspace;

gpui_kit::actions!(recraft, [ShortcutCaptureTab, ShortcutCaptureShiftTab]);

#[derive(Clone)]
struct Message {
    zh: String,
    en: String,
    error: bool,
}

/// The shortcut settings window, the root view of its own OS window.
pub struct ShortcutsPanel {
    workspace: Entity<Workspace>,
    focus: FocusHandle,
    /// Action currently waiting for a chord, if any.
    capturing: Option<ShortcutAction>,
    message: Option<Message>,
    focused_once: bool,
}

impl ShortcutsPanel {
    pub fn new(workspace: Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        cx.observe(&workspace, |_, _, cx| cx.notify()).detach();
        Self {
            workspace,
            focus: cx.focus_handle(),
            capturing: None,
            message: None,
            focused_once: false,
        }
    }

    pub fn title(lang: Lang) -> &'static str {
        pick(lang, "快捷键", "Keyboard shortcuts")
    }

    fn set_message(&mut self, zh: impl Into<String>, en: impl Into<String>, error: bool) {
        self.message = Some(Message {
            zh: zh.into(),
            en: en.into(),
            error,
        });
    }

    fn begin_capture(
        &mut self,
        action: ShortcutAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.capturing = Some(action);
        self.message = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn cancel_capture(&mut self, cx: &mut Context<Self>) {
        self.capturing = None;
        self.set_message("已取消录制", "Recording cancelled", false);
        cx.notify();
    }

    /// Store the captured chord for the action waiting for it. Stays in capture
    /// mode after a conflict so the user can immediately try another chord.
    fn commit_chord(&mut self, chord: KeyChord, window: &mut Window, cx: &mut Context<Self>) {
        let Some(action) = self.capturing else {
            return;
        };
        if action.scopes() & crate::shortcuts::scope::GLOBAL != 0
            && !chord.has_modifier()
            && !chord.is_function_key()
        {
            self.set_message(
                "全局快捷键至少需要 Ctrl/Alt/Shift/Win 或功能键".to_owned(),
                "Global shortcuts need Ctrl/Alt/Shift/Win or a function key".to_owned(),
                true,
            );
            cx.notify();
            return;
        }
        let shared = self.workspace.read(cx).shortcuts.clone();
        let result = crate::shortcuts::write(&shared).set(action, chord.clone());
        match result {
            Ok(()) => {
                self.capturing = None;
                self.set_message(
                    format!("已保存：{} = {}", action.label(Lang::Zh), chord.display()),
                    format!("Saved: {} = {}", action.label(Lang::En), chord.display()),
                    false,
                );
                self.workspace
                    .update(cx, |workspace, cx| workspace.shortcuts_changed(cx));
            }
            Err(other) => {
                self.set_message(
                    format!("与「{}」冲突，请换一个组合", other.label(Lang::Zh)),
                    format!(
                        "Conflicts with \"{}\" — try another combination",
                        other.label(Lang::En)
                    ),
                    true,
                );
            }
        }
        let _ = window;
        cx.notify();
    }

    fn clear_action(&mut self, action: ShortcutAction, cx: &mut Context<Self>) {
        let shared = self.workspace.read(cx).shortcuts.clone();
        crate::shortcuts::write(&shared).clear(action);
        self.capturing = None;
        self.set_message(
            format!("已清除 {} 的快捷键", action.label(Lang::Zh)),
            format!("Cleared the shortcut for {}", action.label(Lang::En)),
            false,
        );
        self.workspace
            .update(cx, |workspace, cx| workspace.shortcuts_changed(cx));
        cx.notify();
    }

    fn reset_action(&mut self, action: ShortcutAction, cx: &mut Context<Self>) {
        let shared = self.workspace.read(cx).shortcuts.clone();
        crate::shortcuts::write(&shared).reset(action);
        self.capturing = None;
        self.set_message(
            format!("已恢复 {} 的默认快捷键", action.label(Lang::Zh)),
            format!("Restored the default for {}", action.label(Lang::En)),
            false,
        );
        self.workspace
            .update(cx, |workspace, cx| workspace.shortcuts_changed(cx));
        cx.notify();
    }

    fn reset_all(&mut self, cx: &mut Context<Self>) {
        let shared = self.workspace.read(cx).shortcuts.clone();
        crate::shortcuts::write(&shared).reset_all();
        self.capturing = None;
        self.set_message(
            "已恢复全部默认快捷键",
            "Restored all default shortcuts",
            false,
        );
        self.workspace
            .update(cx, |workspace, cx| workspace.shortcuts_changed(cx));
        cx.notify();
    }

    fn handle_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.capturing.is_none() {
            if event.keystroke.key == "escape" {
                window.remove_window();
            }
            return;
        }
        cx.stop_propagation();
        let chord = KeyChord::from_keystroke(&event.keystroke);
        if chord.is_modifier_only() {
            return;
        }
        if event.keystroke.key == "escape" && !chord.has_modifier() {
            self.cancel_capture(cx);
            return;
        }
        if !chord.has_modifier() && matches!(chord.key.as_str(), "backspace" | "delete") {
            if let Some(action) = self.capturing {
                self.clear_action(action, cx);
            }
            return;
        }
        self.commit_chord(chord, window, cx);
    }

    fn capture_tab(&mut self, chord: KeyChord, window: &mut Window, cx: &mut Context<Self>) {
        if self.capturing.is_some() {
            self.commit_chord(chord, window, cx);
        }
    }
}

impl Render for ShortcutsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.focused_once {
            self.focused_once = true;
            window.focus(&self.focus, cx);
        }
        let lang = self.workspace.read(cx).lang;
        let binding_of = |action: ShortcutAction| {
            crate::shortcuts::read(&self.workspace.read(cx).shortcuts).binding(action)
        };
        let custom_count =
            crate::shortcuts::read(&self.workspace.read(cx).shortcuts).custom_count();
        let capturing = self.capturing;

        let mut root = div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(crate::theme::surface_0()))
            .text_color(rgb(crate::theme::text()))
            .text_size(px(12.0))
            .track_focus(&self.focus)
            .key_context("recraft-shortcuts")
            .on_action(cx.listener(|this, _: &ShortcutCaptureTab, window, cx| {
                this.capture_tab(KeyChord::parse("tab").expect("tab"), window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &ShortcutCaptureShiftTab, window, cx| {
                    this.capture_tab(KeyChord::parse("shift-tab").expect("shift-tab"), window, cx);
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_key(event, window, cx)
            }));

        // Header.
        let mut header = div()
            .flex_none()
            .px_4()
            .pt_3()
            .pb_2()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(16.0))
                            .child(pick(lang, "快捷键", "Keyboard shortcuts")),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgb(crate::theme::muted()))
                            .child(pick_owned(
                                lang,
                                format!("自定义 {custom_count} 项"),
                                format!("{custom_count} customised"),
                            )),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(rgb(crate::theme::muted()))
                    .child(pick(
                        lang,
                        "点击任意快捷键后按新组合；Esc 取消，Backspace/Delete 清除。修改立即生效并保存。",
                        "Click a shortcut, then press a new chord; Esc cancels, Backspace/Delete clears. Changes apply and save immediately.",
                    )),
            );
        if let Some(action) = capturing {
            header = header.child(
                div()
                    .mt_1()
                    .px_2()
                    .h(px(26.0))
                    .flex()
                    .items_center()
                    .rounded_sm()
                    .bg(rgb(crate::theme::surface_2()))
                    .border_1()
                    .border_color(rgb(crate::theme::accent()))
                    .text_color(rgb(crate::theme::accent()))
                    .child(pick_owned(
                        lang,
                        format!("正在为「{}」录制… 按 Esc 取消", action.label(Lang::Zh)),
                        format!(
                            "Recording \"{}\"… press Esc to cancel",
                            action.label(Lang::En)
                        ),
                    )),
            );
        }
        if let Some(message) = &self.message {
            let color = if message.error {
                crate::theme::danger()
            } else {
                crate::theme::success()
            };
            header = header.child(
                div()
                    .mt_1()
                    .text_size(px(11.0))
                    .text_color(rgb(color))
                    .child(pick_owned(lang, message.zh.clone(), message.en.clone())),
            );
        }
        root = root.child(header);

        // Rows, grouped in the canonical order.
        let groups = [
            ShortcutGroup::Panes,
            ShortcutGroup::Global,
            ShortcutGroup::Navigation,
            ShortcutGroup::Listing,
            ShortcutGroup::Pseudo,
            ShortcutGroup::Lists,
            ShortcutGroup::Ai,
        ];
        let mut body = div().flex().flex_col().gap_1().p_3().w_full();
        for group in groups {
            body = body.child(
                div()
                    .mt_2()
                    .mb_1()
                    .text_size(px(11.0))
                    .text_color(rgb(crate::theme::accent()))
                    .child(group.label(lang)),
            );
            for (index, meta) in SHORTCUTS.iter().enumerate() {
                if meta.group != group {
                    continue;
                }
                let action = meta.action;
                let binding = binding_of(action);
                let is_capturing = capturing == Some(action);
                let is_default = binding == action.default_binding();
                let label = action.label(lang);
                let key_text = if is_capturing {
                    pick(lang, "按下新快捷键…", "Press a key chord…").to_owned()
                } else {
                    binding
                        .as_ref()
                        .map(KeyChord::display)
                        .unwrap_or_else(|| pick(lang, "未绑定", "Unbound").to_owned())
                };
                let key_color = if is_capturing {
                    crate::theme::accent()
                } else if binding.is_some() {
                    crate::theme::text()
                } else {
                    crate::theme::muted()
                };
                let mut row = div()
                    .id(("shortcut-row", index))
                    .test_support()
                    .min_h(px(26.0))
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded_sm()
                    .when(index % 2 == 0, |row| row.bg(rgb(crate::theme::surface_1())))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().child(label.to_owned()))
                            .when(!is_default, |row| {
                                row.child(
                                    div()
                                        .px_1()
                                        .h(px(15.0))
                                        .flex()
                                        .items_center()
                                        .rounded_sm()
                                        .bg(rgb(crate::theme::surface_2()))
                                        .text_size(px(9.5))
                                        .text_color(rgb(crate::theme::muted()))
                                        .child(pick(lang, "自定义", "custom")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id(("shortcut-binding", index))
                            .test_support()
                            .w(px(190.0))
                            .h(px(21.0))
                            .px_2()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_sm()
                            .border_1()
                            .border_color(rgb(if is_capturing {
                                crate::theme::accent()
                            } else {
                                crate::theme::border_strong()
                            }))
                            .bg(rgb(if is_capturing {
                                crate::theme::surface_2()
                            } else {
                                crate::theme::surface_0()
                            }))
                            .text_color(rgb(key_color))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(crate::theme::surface_2())))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.begin_capture(action, window, cx);
                            }))
                            .child(key_text),
                    )
                    .child(
                        div()
                            .id(("shortcut-clear", index))
                            .test_support()
                            .h(px(21.0))
                            .px_2()
                            .flex()
                            .items_center()
                            .rounded_sm()
                            .text_size(px(10.5))
                            .text_color(rgb(if binding.is_some() {
                                crate::theme::text()
                            } else {
                                crate::theme::muted()
                            }))
                            .when(binding.is_some(), |button| {
                                button
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgb(crate::theme::surface_2())))
                                    .on_click(cx.listener(move |this, _, _window, cx| {
                                        this.clear_action(action, cx);
                                    }))
                            })
                            .child(pick(lang, "清除", "Clear")),
                    )
                    .child(
                        div()
                            .id(("shortcut-reset", index))
                            .test_support()
                            .h(px(21.0))
                            .px_2()
                            .flex()
                            .items_center()
                            .rounded_sm()
                            .text_size(px(10.5))
                            .text_color(rgb(if !is_default {
                                crate::theme::text()
                            } else {
                                crate::theme::muted()
                            }))
                            .when(!is_default, |button| {
                                button
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgb(crate::theme::surface_2())))
                                    .on_click(cx.listener(move |this, _, _window, cx| {
                                        this.reset_action(action, cx);
                                    }))
                            })
                            .child(pick(lang, "默认", "Default")),
                    );
                if is_capturing {
                    row = row.border_1().border_color(rgb(crate::theme::accent()));
                }
                body = body.child(row);
            }
        }

        root.child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .border_t_1()
                .border_color(rgb(crate::theme::border()))
                .child(
                    div()
                        .id("shortcuts-scroll")
                        .size_full()
                        .overflow_y_scrollbar()
                        .child(body),
                ),
        )
        .child(
            div()
                .flex_none()
                .px_4()
                .py_2()
                .flex()
                .items_center()
                .justify_between()
                .border_t_1()
                .border_color(rgb(crate::theme::border()))
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgb(crate::theme::muted()))
                        .child(pick(
                            lang,
                            "对话框 Enter / Esc、方向键与文本编辑按键保持固定。",
                            "Dialog Enter / Esc, arrow keys and text-editing keys stay fixed.",
                        )),
                )
                .child(
                    div()
                        .id("shortcuts-reset-all")
                        .test_support()
                        .px_2()
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .rounded_sm()
                        .border_1()
                        .border_color(rgb(crate::theme::border()))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(crate::theme::surface_2())))
                        .on_click(cx.listener(|this, _, _window, cx| this.reset_all(cx)))
                        .child(pick(lang, "恢复全部默认", "Restore all defaults")),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{Bounds, TestAppContext, WindowBounds, WindowOptions, open_window, size};

    fn open_panel(
        cx: &mut TestAppContext,
    ) -> (
        gpui_kit::AnyWindowHandle,
        Entity<ShortcutsPanel>,
        Entity<Workspace>,
    ) {
        cx.update(|cx| {
            cx.bind_keys([
                gpui_kit::KeyBinding::new("tab", ShortcutCaptureTab, Some("recraft-shortcuts")),
                gpui_kit::KeyBinding::new(
                    "shift-tab",
                    ShortcutCaptureShiftTab,
                    Some("recraft-shortcuts"),
                ),
            ]);
        });
        let workspace = cx.update(|cx| cx.new(Workspace::empty));
        let (handle, panel) = cx
            .update(|cx| {
                open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: Default::default(),
                            size: size(px(900.0), px(2400.0)),
                        })),
                        ..Default::default()
                    },
                    cx,
                    move |_window, cx| {
                        let workspace = workspace.clone();
                        cx.new(|cx| ShortcutsPanel::new(workspace, cx))
                    },
                )
            })
            .expect("open shortcut settings window");
        // Re-read the workspace entity through the panel so callers can share it.
        let workspace = cx.update(|cx| panel.read(cx).workspace.clone());
        (handle, panel, workspace)
    }

    #[gpui_kit::test]
    fn a_row_captures_a_new_key_and_applies_it_live(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, panel, workspace) = open_panel(cx);
        let goto = SHORTCUTS
            .iter()
            .position(|meta| meta.action == ShortcutAction::ListingGoto)
            .expect("goto row");
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(("shortcut-binding", goto), cx);
            window.render_frame(cx);
            assert_eq!(panel.read(cx).capturing, Some(ShortcutAction::ListingGoto));
            window.press("f4", cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| {
            let shortcuts = crate::shortcuts::read(&workspace.read(cx).shortcuts);
            assert_eq!(
                shortcuts.binding(ShortcutAction::ListingGoto),
                Some(KeyChord::parse("f4").expect("f4"))
            );
            assert_eq!(panel.read(cx).capturing, None);
        });
    }

    #[gpui_kit::test]
    fn a_conflicting_key_is_rejected_and_names_the_other_action(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, panel, workspace) = open_panel(cx);
        let goto = SHORTCUTS
            .iter()
            .position(|meta| meta.action == ShortcutAction::ListingGoto)
            .expect("goto row");
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(("shortcut-binding", goto), cx);
            window.render_frame(cx);
            window.press("n", cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| {
            let shortcuts = crate::shortcuts::read(&workspace.read(cx).shortcuts);
            assert_eq!(
                shortcuts.binding(ShortcutAction::ListingGoto),
                ShortcutAction::ListingGoto.default_binding(),
                "the conflict must not overwrite the old binding"
            );
            assert_eq!(panel.read(cx).capturing, Some(ShortcutAction::ListingGoto));
            let message = panel.read(cx).message.clone().expect("conflict message");
            assert!(message.error);
            assert!(message.zh.contains("重命名"), "{}", message.zh);
        });
        cx.update_window(handle, |_, window, cx| {
            window.press("escape", cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| assert_eq!(panel.read(cx).capturing, None));
    }

    #[gpui_kit::test]
    fn clearing_and_resetting_rows_update_the_binding_and_keep_other_rows(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, panel, workspace) = open_panel(cx);
        let goto = SHORTCUTS
            .iter()
            .position(|meta| meta.action == ShortcutAction::ListingGoto)
            .expect("goto row");
        let comment = SHORTCUTS
            .iter()
            .position(|meta| meta.action == ShortcutAction::ListingComment)
            .expect("comment row");
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(("shortcut-clear", goto), cx);
            window.click(("shortcut-clear", comment), cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| {
            let shortcuts = crate::shortcuts::read(&workspace.read(cx).shortcuts);
            assert_eq!(shortcuts.binding(ShortcutAction::ListingGoto), None);
            assert_eq!(shortcuts.binding(ShortcutAction::ListingComment), None);
            assert_eq!(
                shortcuts.binding(ShortcutAction::ListingPalette),
                ShortcutAction::ListingPalette.default_binding()
            );
        });
        cx.update_window(handle, |_, window, cx| {
            window.click(("shortcut-reset", goto), cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| {
            let shortcuts = crate::shortcuts::read(&workspace.read(cx).shortcuts);
            assert_eq!(
                shortcuts.binding(ShortcutAction::ListingGoto),
                ShortcutAction::ListingGoto.default_binding()
            );
            assert_eq!(shortcuts.binding(ShortcutAction::ListingComment), None);
            assert_eq!(panel.read(cx).capturing, None);
        });
    }

    #[gpui_kit::test]
    fn tab_is_captured_instead_of_moving_focus(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, panel, workspace) = open_panel(cx);
        let send = SHORTCUTS
            .iter()
            .position(|meta| meta.action == ShortcutAction::AiSend)
            .expect("AI send row");
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(("shortcut-binding", send), cx);
            window.render_frame(cx);
            window.press("tab", cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| {
            let shared = crate::shortcuts::read(&workspace.read(cx).shortcuts);
            assert_eq!(
                shared.binding(ShortcutAction::AiSend),
                Some(KeyChord::parse("tab").expect("tab"))
            );
            assert_eq!(panel.read(cx).capturing, None);
        });
    }
}
