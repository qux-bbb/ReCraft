// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Pseudo-C pane (ADR-017 C3): line-number gutter, syntax colouring, row cursor,
//! `/` for the trailing comment and `V` for a stack-variable rename.
//!
//! The pane owns its cursor so the same widget can later host stack-variable
//! renames (C5). Commands go through the shell like every other edit.
//!
//! The listing follows IDA's pseudocode window: the gutter shows **line
//! numbers**, not addresses (the address of a row is on the gutter's tooltip),
//! and the C text is painted per token by [`crate::syntax`].

use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::*;
use gpui_kit::{
    Context, Focusable, HighlightStyle, IntoElement, MouseButton, SharedString, StyledText,
    TestSupportExt, TextAlign, UniformListScrollHandle, Window, div, rgb, uniform_list,
};

use recraft_common::Address;

use crate::metrics::px;
use crate::syntax;

pub const ROW_H: f32 = 19.0;

/// Width reserved for one gutter digit. The font is 12 px Consolas (~6.6 px per
/// character); the margin keeps a five-digit count inside the gutter when the
/// system falls back to a wider monospace face. The number is right-aligned, so
/// a little slack only widens the empty space left of it.
const DIGIT_W: f32 = 8.0;

/// Edits the pane raises; the workspace executes them against the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Trailing pseudo-C comment (`CommentKind::Pseudo`); empty text deletes it.
    Trailing(Address, String),
    /// Rename the stack variable at `offset` in the function owning `Address`.
    VarName(Address, i64, String),
    /// IDA's Tab from the pseudocode view: go back to the listing.
    FocusListing,
    /// `X`: list the references to `target` (a string's data or a name the row
    /// resolves). `anchor` is the row's statement address, so the window measures
    /// Up/Down from the statement the user was reading.
    XrefsTo { target: Address, anchor: Address },
    /// `Ctrl+J`: list the references the cursor row's instruction makes.
    XrefsFrom(Address),
    /// Double-click: follow `addr` in the listing.
    Follow(Address),
}

gpui_kit::actions!(recraft_pseudo, [ToggleListing]);

/// One decompiled row: the address it maps back to, its text, and the coloured
/// slices of it. The spans are found once when the body is installed, not on
/// every frame.
pub struct Row {
    pub addr: u64,
    /// `SharedString` so a frame clones a refcount, not the text.
    pub text: SharedString,
    spans: Vec<syntax::Span>,
}

impl Row {
    pub fn new(addr: u64, text: impl Into<SharedString>) -> Self {
        let text: SharedString = text.into();
        let spans = syntax::spans(&text);
        Self { addr, text, spans }
    }

    /// What [`StyledText`] paints for this row: every token's byte range and its
    /// class colour. Kept separate from `render` so the colouring can be asserted
    /// without a window.
    fn highlights(&self) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
        self.spans
            .iter()
            .map(|span| {
                (
                    span.start..span.end,
                    HighlightStyle {
                        color: Some(rgb(span.kind.color()).into()),
                        ..Default::default()
                    },
                )
            })
            .collect()
    }
}

pub struct PseudoView {
    rows: std::sync::Arc<Vec<Row>>,
    /// Quoted C literals of the current body, with the data address each one names
    /// (`"Unknown exception"` → `.rdata`). `X` and double-click resolve a row's
    /// literal through this table instead of guessing from the instruction address.
    literals: Vec<(String, Address)>,
    title: String,
    pub cursor: usize,
    focus: gpui_kit::FocusHandle,
    /// Keeps the row cursor on screen while the arrow keys walk the body.
    scroll: UniformListScrollHandle,
    /// Open quick-input bar: `(address, text)`.
    prompt: Option<PromptState>,
    pending: Vec<Command>,
    /// Shared language cell (0 = zh, 1 = en): the title fallback and the prompt
    /// labels follow a switch on the next frame.
    lang_cell: std::sync::Arc<std::sync::atomic::AtomicU8>,
}

impl PseudoView {
    /// Move keyboard focus into the pseudocode, the way clicking a row does (see
    /// `DisasmView::focus_view`).
    pub fn focus_view(&self, window: &mut gpui_kit::Window, cx: &mut gpui_kit::App) {
        window.focus(&self.focus, cx);
    }

    pub fn new(
        lang_cell: std::sync::Arc<std::sync::atomic::AtomicU8>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            rows: std::sync::Arc::new(Vec::new()),
            literals: Vec::new(),
            title: String::new(),
            cursor: 0,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            prompt: None,
            pending: Vec::new(),
            lang_cell,
        }
    }

    /// New pseudo-C body (after a jump or an edit).
    pub fn replace(
        &mut self,
        rows: std::sync::Arc<Vec<(u64, String)>>,
        literals: Vec<(String, Address)>,
        title: String,
        cx: &mut Context<Self>,
    ) {
        self.rows = std::sync::Arc::new(
            rows.iter()
                .map(|(addr, text)| Row::new(*addr, text.clone()))
                .collect(),
        );
        self.literals = literals;
        self.title = title;
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
        self.scroll_to_cursor();
        cx.notify();
    }

    pub fn take_commands(&mut self) -> Vec<Command> {
        std::mem::take(&mut self.pending)
    }

    /// Queue a command as if a key or double click raised it (workspace tests
    /// cannot reach the private queue, and the real key path is covered above).
    #[cfg(test)]
    pub fn push_for_test(&mut self, command: Command) {
        self.pending.push(command);
    }

    pub fn cursor_row(&self) -> Option<(Address, String)> {
        self.rows
            .get(self.cursor)
            .map(|row| (Address(row.addr), row.text.to_string()))
    }

    /// Data address of the first quoted literal on `text`, if this body recorded it.
    fn literal_address(&self, text: &str) -> Option<Address> {
        let literal = first_string_literal(text)?;
        let quoted = format!("\"{literal}\"");
        self.literals
            .iter()
            .find(|(known, _)| *known == quoted)
            .map(|(_, addr)| *addr)
    }

    /// Keep the current row inside the viewport; the list only scrolls when the
    /// row is out of view.
    fn scroll_to_cursor(&self) {
        self.scroll
            .scroll_to_item(self.cursor, gpui_kit::ScrollStrategy::Nearest);
    }

    /// Move the row cursor, clamped to the body, and bring it into view.
    fn move_cursor(&mut self, to: usize) {
        self.cursor = to.min(self.rows.len().saturating_sub(1));
        self.scroll_to_cursor();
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
        let lang = crate::i18n::lang_of(&self.lang_cell);
        let rows = self.rows.clone();
        let count = rows.len();
        let cursor = self.cursor;
        // Fixed gutter width for the whole body: the numbers stay put while the
        // code clips at the pane edge, and two digits keep small functions from
        // producing a gutter narrower than their neighbours.
        let digits = count.max(1).to_string().len().max(2);
        let gutter_w = digits as f32 * DIGIT_W;
        let focus = self.focus.clone();
        let entity = cx.entity();
        let list = uniform_list("pseudo-lines", count, move |range, _window, _cx| {
            let mut out = Vec::with_capacity(range.len());
            for ix in range {
                let row = &rows[ix];
                let number = format!("{:>width$}", ix + 1, width = digits);
                let text = StyledText::new(row.text.clone()).with_highlights(row.highlights());
                let addr = row.addr;
                let this = entity.clone();
                let row_focus = focus.clone();
                let mut line = div()
                    .id(("pseudo-row", ix))
                    .test_support()
                    .h(px(ROW_H))
                    .w(px(0.0))
                    .min_w_full()
                    .px_2()
                    .flex()
                    .items_center()
                    .text_size(px(12.0))
                    .font_family("Consolas")
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                        // Clicking a row puts the cursor there, the way IDA's
                        // listing does, and keeps the pane's key handlers bound.
                        window.focus(&row_focus, cx);
                        this.update(cx, |this, cx| {
                            this.move_cursor(ix);
                            // A double click follows the item, like the listing:
                            // a string literal opens its data, anything else the
                            // row's own address.
                            if event.click_count >= 2 {
                                let target = this.rows.get(ix).map(|row| {
                                    this.literal_address(&row.text).unwrap_or(Address(row.addr))
                                });
                                if let Some(target) = target {
                                    this.pending.push(Command::Follow(target));
                                }
                            }
                            cx.notify();
                        });
                    });
                if ix == cursor {
                    line = line.bg(rgb(crate::theme::listing().cursor_bg));
                } else {
                    line = line.hover(|style| style.bg(rgb(crate::theme::listing().alt)));
                }
                out.push(
                    line.child(
                        // The address the row maps back to stays available on the
                        // gutter's tooltip without spending a second column.
                        div()
                            .id(("pseudo-gutter", ix))
                            .test_support()
                            .w(px(gutter_w))
                            .text_align(TextAlign::Right)
                            .text_color(rgb(crate::theme::listing().line_number))
                            .tooltip(move |window, cx| {
                                Tooltip::new(format!("{addr:016X}")).build(window, cx)
                            })
                            .child(number),
                    )
                    .child(
                        div()
                            .id(("pseudo-code", ix))
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .pl(px(10.0))
                            .text_color(rgb(crate::theme::text()))
                            .child(text),
                    ),
                );
            }
            out
        })
        .track_scroll(&self.scroll);

        let mut body = div()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(rgb(crate::theme::surface_0()))
            .track_focus(&self.focus)
            // Tab inside the pseudocode returns to the listing, the other half of the
            // listing's Tab binding (ADR-017 D5).
            .key_context("recraft-pseudo")
            .on_action(cx.listener(|this, _: &ToggleListing, _window, cx| {
                crate::shell::keylog("pseudo-action ToggleListing");
                this.pending.push(Command::FocusListing);
                cx.notify();
            }))
            .on_mouse_down(gpui_kit::MouseButton::Left, {
                let focus = self.focus.clone();
                move |_event, window, cx| window.focus(&focus, cx)
            })
            .on_key_down(
                cx.listener(|this, event: &gpui_kit::KeyDownEvent, _window, cx| {
                    if event.keystroke.key == "tab" {
                        crate::shell::keylog("pseudo-keydown tab");
                    }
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
                    let rows = this.rows.len().saturating_sub(1);
                    let command = event.keystroke.modifiers.control;
                    match event.keystroke.key.as_str() {
                        "down" => this.move_cursor(this.cursor + 1),
                        "up" => this.move_cursor(this.cursor.saturating_sub(1)),
                        "pagedown" => this.move_cursor(this.cursor + 20),
                        "pageup" => this.move_cursor(this.cursor.saturating_sub(20)),
                        "home" => this.move_cursor(0),
                        "end" => this.move_cursor(rows),
                        "/" => this.open_prompt(PromptKind::Comment, String::new()),
                        "v" => {
                            if let Some((_, text)) = this.cursor_row()
                                && let (Some(offset), Some(token)) =
                                    (var_offset(&text), var_token(&text))
                            {
                                this.open_prompt(PromptKind::Var(offset), token);
                            }
                        }
                        // IDA's `X`: look up the string literal on this row first;
                        // a row without one asks about its own instruction, the way
                        // the listing's cursor does.
                        "x" if !command => {
                            if let Some((addr, text)) = this.cursor_row() {
                                let target = this.literal_address(&text).unwrap_or(addr);
                                this.pending.push(Command::XrefsTo {
                                    target,
                                    anchor: addr,
                                });
                            }
                        }
                        "j" if command => {
                            if let Some((addr, _)) = this.cursor_row() {
                                this.pending.push(Command::XrefsFrom(addr));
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
                        crate::i18n::pick_owned(lang, "伪代码".to_owned(), "Pseudo-code".to_owned())
                    } else {
                        self.title.clone()
                    }),
            );

        if let Some(prompt) = &self.prompt {
            let label = match prompt.kind {
                PromptKind::Comment => crate::i18n::pick_owned(
                    lang,
                    format!("行尾注释 {:016X}", prompt.addr.0),
                    format!("Trailing comment {:016X}", prompt.addr.0),
                ),
                PromptKind::Var(offset) => crate::i18n::pick_owned(
                    lang,
                    format!("栈变量 var_{offset:X} @ {:016X}", prompt.addr.0),
                    format!("Stack slot var_{offset:X} @ {:016X}", prompt.addr.0),
                ),
            };
            let text = &prompt.text;
            body =
                body.child(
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
                        .child(div().text_color(rgb(crate::theme::muted())).child(
                            crate::i18n::pick(
                                lang,
                                "Enter 写回 · Esc 取消",
                                "Enter writes back · Esc cancels",
                            ),
                        )),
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
                        let mut view = PseudoView::new(
                            std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0)),
                            cx,
                        );
                        view.rows = std::sync::Arc::new(vec![
                            Row::new(0x140001000, "int main(int argc)".to_owned()),
                            Row::new(0x140001004, "  var_30 = 0;".to_owned()),
                            Row::new(
                                0x140001008,
                                "  return arg1->field_8 ? arg1->field_8 : \"Unknown exception\";"
                                    .to_owned(),
                            ),
                        ]);
                        view.literals =
                            vec![("\"Unknown exception\"".to_owned(), Address(0x140002000))];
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
                Address(0x140001004),
                0x30,
                "count".to_owned()
            )]
        );
    }

    #[gpui_kit::test]
    fn rows_draw_a_line_number_gutter_without_an_address_column(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, _view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let bounds = |id: (&'static str, usize)| window.find(id).bounds();
            let row = bounds(("pseudo-row", 0));
            let gutter = bounds(("pseudo-gutter", 0));
            let code = bounds(("pseudo-code", 0));
            let other = bounds(("pseudo-gutter", 1));
            assert!(
                gutter.origin.x < code.origin.x,
                "the line number must sit left of the code: {gutter:?} vs {code:?}"
            );
            assert!(
                gutter.origin.x + gutter.size.width <= code.origin.x,
                "the gutter must not run into the code: {gutter:?} vs {code:?}"
            );
            // The old layout spent 140 px on an address column; with line numbers
            // the code starts right after a two-digit gutter.
            assert!(
                code.origin.x <= px(40.0),
                "the code must start at the gutter, not after an address column: {code:?}"
            );
            assert_eq!(
                gutter.size.width, other.size.width,
                "both rows must reserve the same gutter width"
            );
            assert_eq!(other.origin.x, gutter.origin.x);
            assert!(
                row.size.width > code.origin.x,
                "the row must span the pane, got {row:?}"
            );
            // The gutter carries the row address as a tooltip; hovering it must
            // keep hit-testing intact and the next frame must still paint.
            window.hover(("pseudo-gutter", 0usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn clicking_a_row_moves_the_cursor(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("pseudo-row", 1usize), cx);
            assert_eq!(view.read(cx).cursor, 1);
            window.press("up", cx);
            assert_eq!(view.read(cx).cursor, 0, "arrows walk from the clicked row");
        })
        .unwrap();
        // Stepping past the end clamps to the last row instead of panicking.
        cx.update(|cx| view.update(cx, |view, _| view.move_cursor(999)));
        assert_eq!(cx.update(|cx| view.read(cx).cursor), 2);
    }

    #[gpui_kit::test]
    fn x_on_a_string_literal_raises_xrefs_to_its_data(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("down", cx);
            window.press("down", cx);
            window.press("x", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::XrefsTo {
                target: Address(0x140002000),
                anchor: Address(0x140001008),
            }]
        );
    }

    #[gpui_kit::test]
    fn x_on_a_row_without_a_literal_asks_about_the_row(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("x", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::XrefsTo {
                target: Address(0x140001000),
                anchor: Address(0x140001000),
            }]
        );
    }

    #[gpui_kit::test]
    fn ctrl_j_raises_xrefs_from_the_row(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("down", cx);
            window.press("down", cx);
            window.press("ctrl-j", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(commands, vec![Command::XrefsFrom(Address(0x140001008))]);
    }

    #[gpui_kit::test]
    fn double_clicking_a_string_follows_its_data(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.double_click(("pseudo-row", 2usize), cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(commands, vec![Command::Follow(Address(0x140002000))]);
    }

    #[test]
    fn first_string_literal_keeps_escaped_quotes() {
        assert_eq!(
            super::first_string_literal("  return \"ReCraft analysis corpus\";"),
            Some("ReCraft analysis corpus")
        );
        assert_eq!(
            super::first_string_literal("  puts(\"a\\\"b\");"),
            Some("a\\\"b")
        );
        assert_eq!(super::first_string_literal("  var_30 = 0;"), None);
        assert_eq!(super::first_string_literal("  \"open"), None);
    }

    #[test]
    fn every_row_carries_the_spans_and_colours_of_its_own_text() {
        let row = Row::new(0x140001008, "  v5 = 0x20; // note".to_owned());
        let kinds: Vec<_> = row.spans.iter().map(|span| span.kind).collect();
        assert_eq!(kinds, vec![syntax::Kind::Number, syntax::Kind::Comment]);
        for span in &row.spans {
            assert!(!span.text(&row.text).is_empty());
        }
        // The paint path gets exactly those ranges, in the class colours.
        let highlights = row.highlights();
        assert_eq!(highlights.len(), 2);
        assert_eq!(highlights[0].0, 7..11);
        assert_eq!(
            highlights[0].1.color,
            Some(rgb(syntax::Kind::Number.color()).into())
        );
        assert_eq!(highlights[1].0, 13..20);
        assert_eq!(
            highlights[1].1.color,
            Some(rgb(syntax::Kind::Comment.color()).into())
        );
        // An empty row has nothing to colour and must not be a special case.
        assert!(Row::new(0, String::new()).spans.is_empty());
        assert!(Row::new(0, String::new()).highlights().is_empty());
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

/// Inner text of the first C string literal in `text`, without its quotes.
///
/// Escaped quotes (`\"`) stay part of the literal, so the slice still matches the
/// quoted text the decompiler recorded for that string.
pub fn first_string_literal(text: &str) -> Option<&str> {
    let mut open: Option<usize> = None;
    let mut escaped = false;
    for (byte, ch) in text.char_indices() {
        let Some(start) = open else {
            if ch == '"' {
                open = Some(byte + 1);
            }
            continue;
        };
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(&text[start..byte]);
        }
    }
    None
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
