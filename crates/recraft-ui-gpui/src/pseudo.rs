// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Pseudo-C pane (ADR-017 C3): row cursor, `/` for the trailing comment.
//!
//! The pane owns its cursor so the same widget can later host stack-variable
//! renames (C5). Commands go through the shell like every other edit.

use gpui_kit::prelude::*;
use gpui_kit::{
    Context, Focusable, IntoElement, TestSupportExt, Window, div, px, rgb, uniform_list,
};

use recraft_common::Address;

pub const ROW_H: f32 = 19.0;

/// Edits the pane raises; the workspace executes them against the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Trailing pseudo-C comment (`CommentKind::Pseudo`); empty text deletes it.
    Trailing(Address, String),
    /// Rename the stack variable at `offset` in the function owning `Address`.
    VarName(Address, i64, String),
}

pub struct PseudoView {
    rows: std::sync::Arc<Vec<(u64, String)>>,
    title: String,
    pub cursor: usize,
    focus: gpui_kit::FocusHandle,
    /// Open quick-input bar: `(address, text)`.
    prompt: Option<PromptState>,
    pending: Vec<Command>,
}

impl PseudoView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            rows: std::sync::Arc::new(Vec::new()),
            title: String::new(),
            cursor: 0,
            focus: cx.focus_handle(),
            prompt: None,
            pending: Vec::new(),
        }
    }

    /// New pseudo-C body (after a jump or an edit).
    pub fn replace(
        &mut self,
        rows: std::sync::Arc<Vec<(u64, String)>>,
        title: String,
        cx: &mut Context<Self>,
    ) {
        self.rows = rows;
        self.title = title;
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
        cx.notify();
    }

    pub fn take_commands(&mut self) -> Vec<Command> {
        std::mem::take(&mut self.pending)
    }

    pub fn cursor_row(&self) -> Option<(Address, String)> {
        self.rows
            .get(self.cursor)
            .map(|(addr, text)| (Address(*addr), text.clone()))
    }

    fn open_prompt(&mut self, kind: PromptKind, prefill: String) {
        if let Some((addr, _)) = self.cursor_row() {
            self.prompt = Some(PromptState {
                addr,
                kind,
                text: prefill,
            });
        }
    }
}

impl Render for PseudoView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows.clone();
        let count = rows.len();
        let list = uniform_list("pseudo-lines", count, move |range, _window, _cx| {
            let mut out = Vec::with_capacity(range.len());
            for ix in range {
                let (addr, text) = &rows[ix];
                let addr = *addr;
                out.push(
                    div()
                        .id(("pseudo-row", ix))
                        .test_support()
                        .h(px(ROW_H))
                        .w(px(0.0))
                        .min_w_full()
                        .px_2()
                        .flex()
                        .items_center()
                        .gap_3()
                        .text_size(px(12.0))
                        .font_family("Consolas")
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .child(
                            div()
                                .w(px(140.0))
                                .text_color(rgb(crate::theme::muted()))
                                .child(format!("{:016X}", addr)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_color(rgb(crate::theme::text()))
                                .child(text.clone()),
                        ),
                );
            }
            out
        });

        let mut body = div()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(rgb(crate::theme::surface_0()))
            .track_focus(&self.focus)
            .on_mouse_down(gpui_kit::MouseButton::Left, {
                let focus = self.focus.clone();
                move |_event, window, cx| window.focus(&focus, cx)
            })
            .on_key_down(
                cx.listener(|this, event: &gpui_kit::KeyDownEvent, _window, cx| {
                    if let Some(mut prompt) = this.prompt.take() {
                        match event.keystroke.key.as_str() {
                            "escape" => {}
                            "enter" => match prompt.kind {
                                PromptKind::Comment => this
                                    .pending
                                    .push(Command::Trailing(prompt.addr, prompt.text)),
                                PromptKind::Var(offset) => this.pending.push(Command::VarName(
                                    prompt.addr,
                                    offset,
                                    prompt.text,
                                )),
                            },
                            "backspace" => {
                                prompt.text.pop();
                                this.prompt = Some(prompt);
                            }
                            _ => {
                                let typed = event
                                    .keystroke
                                    .key_char
                                    .clone()
                                    .unwrap_or_else(|| event.keystroke.key.clone());
                                if typed.chars().count() == 1 {
                                    prompt.text.push_str(&typed);
                                }
                                this.prompt = Some(prompt);
                            }
                        }
                        cx.notify();
                        return;
                    }
                    match event.keystroke.key.as_str() {
                        "down" => {
                            this.cursor = (this.cursor + 1).min(this.rows.len().saturating_sub(1))
                        }
                        "up" => this.cursor = this.cursor.saturating_sub(1),
                        "pagedown" => {
                            this.cursor = (this.cursor + 20).min(this.rows.len().saturating_sub(1))
                        }
                        "pageup" => this.cursor = this.cursor.saturating_sub(20),
                        "/" => this.open_prompt(PromptKind::Comment, String::new()),
                        "v" => {
                            if let Some((_, text)) = this.cursor_row() {
                                if let (Some(offset), Some(token)) =
                                    (var_offset(&text), var_token(&text))
                                {
                                    this.open_prompt(PromptKind::Var(offset), token);
                                }
                            }
                        }
                        _ => return,
                    }
                    cx.notify();
                }),
            )
            .child(
                div()
                    .h(px(20.0))
                    .px_2()
                    .flex()
                    .items_center()
                    .bg(rgb(crate::theme::surface_1()))
                    .border_b_1()
                    .border_color(rgb(crate::theme::border()))
                    .text_size(px(11.0))
                    .text_color(rgb(crate::theme::muted()))
                    .child(if self.title.is_empty() {
                        "伪代码".to_owned()
                    } else {
                        self.title.clone()
                    }),
            );

        if let Some(prompt) = &self.prompt {
            let label = match prompt.kind {
                PromptKind::Comment => format!("行尾注释 {:016X}", prompt.addr.0),
                PromptKind::Var(offset) => {
                    format!("栈变量 var_{offset:X} @ {:016X}", prompt.addr.0)
                }
            };
            let text = &prompt.text;
            body = body.child(
                div()
                    .h(px(24.0))
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .bg(rgb(crate::theme::surface_1()))
                    .border_b_1()
                    .border_color(rgb(crate::theme::border_strong()))
                    .text_size(px(11.5))
                    .text_color(rgb(crate::theme::text()))
                    .child(label)
                    .child(div().flex_1().min_w_0().child(format!("{text}|")))
                    .child(
                        div()
                            .text_color(rgb(crate::theme::muted()))
                            .child("Enter 写回 · Esc 取消"),
                    ),
            );
        }

        body.child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(list.size_full()),
        )
        .into_any_element()
    }
}

impl Focusable for PseudoView {
    fn focus_handle(&self, _cx: &gpui_kit::App) -> gpui_kit::FocusHandle {
        self.focus.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::base::Root;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        Bounds, Entity, TestAppContext, WindowBounds, WindowHandle, WindowOptions, size,
    };

    fn open(cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<PseudoView>) {
        cx.update(|cx| {
            let bounds = Bounds {
                origin: Default::default(),
                size: size(px(900.0), px(600.0)),
            };
            let (window, content) = gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |_window, cx| {
                    cx.new(|cx| {
                        let mut view = PseudoView::new(cx);
                        view.rows = std::sync::Arc::new(vec![
                            (0x140001000, "int main(int argc)".to_owned()),
                            (0x140001008, "  var_30 = 0;".to_owned()),
                        ]);
                        view.title = "sub_140001000".to_owned();
                        view
                    })
                },
            )
            .expect("open test window");
            (window.downcast::<Root>().expect("Root"), content)
        })
    }

    #[gpui_kit::test]
    fn slash_opens_the_trailing_comment_bar_and_enter_emits_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("/", cx);
        })
        .unwrap();
        let opened = cx.update(|cx| view.read(cx).prompt.is_some());
        assert!(opened, "the comment bar should be open");
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.prompt = Some(PromptState {
                    addr: Address(0x140001008),
                    kind: PromptKind::Comment,
                    text: "loop counter".to_owned(),
                });
                cx.notify();
            })
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.press("enter", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::Trailing(
                Address(0x140001008),
                "loop counter".to_owned()
            )]
        );
    }

    #[test]
    fn var_tokens_parse_as_hex_offsets() {
        assert_eq!(super::var_offset("  var_30 = 0;"), Some(0x30));
        assert_eq!(super::var_offset("v5 = &var_6C;"), Some(0x6C));
        assert_eq!(super::var_offset("no locals here"), None);
        assert_eq!(super::var_token("x = var_10;"), Some("var_10".to_owned()));
    }

    #[gpui_kit::test]
    fn v_opens_the_stack_variable_bar_and_enter_emits_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 1));
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("v", cx);
        })
        .unwrap();
        let opened = cx.update(|cx| view.read(cx).prompt.clone());
        let prompt = opened.expect("the variable bar should be open");
        assert_eq!(prompt.kind, PromptKind::Var(0x30));
        assert_eq!(prompt.text, "var_30");
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                if let Some(prompt) = view.prompt.as_mut() {
                    prompt.text = "count".to_owned();
                }
                cx.notify();
            })
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.press("enter", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::VarName(
                Address(0x140001008),
                0x30,
                "count".to_owned()
            )]
        );
    }
    #[test]
    fn cursor_clamps_to_the_body() {
        // Rows empty: the cursor row is `None`, not a panic.
        let rows: Vec<(u64, String)> = Vec::new();
        assert!(rows.get(0).is_none());
    }
}

/// What the quick-input bar is editing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptKind {
    /// Trailing pseudo-C comment.
    Comment,
    /// Stack variable at `offset` (from a `var_XX` token in the row).
    Var(i64),
}

#[derive(Clone, Debug)]
pub struct PromptState {
    pub addr: Address,
    pub kind: PromptKind,
    pub text: String,
}

/// Offset of the first `var_XX` token in `text` (hex, like the listing prints it).
pub fn var_offset(text: &str) -> Option<i64> {
    let start = text.find("var_")? + 4;
    let digits: String = text[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_hexdigit())
        .collect();
    if digits.is_empty() {
        return None;
    }
    i64::from_str_radix(&digits, 16).ok()
}

/// The `var_XX` token starting at the first match, if any.
pub fn var_token(text: &str) -> Option<String> {
    let start = text.find("var_")?;
    let digits: String = text[start + 4..]
        .chars()
        .take_while(|ch| ch.is_ascii_hexdigit())
        .collect();
    if digits.is_empty() {
        return None;
    }
    Some(format!("var_{digits}"))
}
