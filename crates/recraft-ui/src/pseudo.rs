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

use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::*;
use gpui_kit::{
    Context, Focusable, HighlightStyle, IntoElement, MouseButton, SharedString, StyledText,
    TestSupportExt, TextAlign, UniformListScrollHandle, Window, div, rgb, uniform_list,
};

use recraft_common::Address;
use std::ops::Range;

use crate::metrics::px;
use crate::syntax;

pub const ROW_H: f32 = 19.0;

/// Space the gutter reserves left of the line number for the fold toggle.
const FOLD_W: f32 = 12.0;

/// The single row IDA leaves behind when the local declarations are collapsed.
const COLLAPSED_ZH: &str = "    // [局部变量声明已折叠，按 + 展开]";
const COLLAPSED_EN: &str = "    // [COLLAPSED LOCAL DECLARATIONS. PRESS + TO EXPAND]";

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

/// One displayed row: a decompiled row, or the line that stands in for the
/// collapsed local-variable declarations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Row(usize),
    Folded,
}

fn is_identifier(token: &str) -> bool {
    let mut chars = token.chars();
    chars
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// Whether `text` is one line of the declaration block the decompiler emits
/// after the function signature: `uint32 v4; // rax` or `uint8 var_30[0x28];`.
///
/// The first body statement must never be mistaken for a declaration, so a
/// statement keyword in type position (`return sub_…;`, `goto loc_…;`) rejects
/// the line, as do initialisers and calls. Anything this does not recognise
/// stops the block: the fold then covers the declarations before it, nothing
/// of the body, which is safe even if the decompiler grows a new local form.
fn is_declaration(text: &str) -> bool {
    let line = text.trim();
    if line.is_empty() || line.starts_with("//") || line.starts_with("/*") {
        return false;
    }
    let code = match line.split_once("//") {
        Some((code, _)) => code.trim_end(),
        None => line,
    };
    let Some(inner) = code.strip_suffix(';') else {
        return false;
    };
    if inner.contains('=') || inner.contains('(') {
        return false;
    }
    let mut parts = inner.split_whitespace();
    let (Some(ty), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let keyword = matches!(
        ty,
        "return"
            | "goto"
            | "case"
            | "default"
            | "if"
            | "else"
            | "while"
            | "for"
            | "do"
            | "switch"
            | "break"
            | "continue"
            | "sizeof"
    );
    if keyword || !is_identifier(ty) {
        return false;
    }
    match name.split_once('[') {
        Some((base, rest)) => {
            is_identifier(base)
                && rest.strip_suffix(']').is_some_and(|size| {
                    !size.is_empty()
                        && size.chars().all(|ch| {
                            ch.is_ascii_alphanumeric()
                                || matches!(ch, '_' | 'x' | 'X' | '+' | '-' | '*' | '/')
                        })
                })
        }
        None => is_identifier(name),
    }
}

/// The local-variable declaration block of `rows`: its function (the signature
/// row's address) and the raw row range it covers.
///
/// The decompiler writes the block contiguously after the signature (`) {`),
/// which is also how `recraft_decompile` finds it to insert the declarations.
fn local_declarations(rows: &[(u64, String)]) -> Option<(u64, Range<usize>)> {
    let signature = rows.iter().position(|(_, text)| {
        let trimmed = text.trim_start();
        !trimmed.starts_with("//") && text.trim_end().ends_with(") {")
    })?;
    let start = signature + 1;
    let end = start
        + rows[start..]
            .iter()
            .take_while(|(_, text)| is_declaration(text))
            .count();
    (end > start).then(|| (rows[signature].0, start..end))
}

pub struct PseudoView {
    /// Every row the decompiler returned, including folded declarations.
    rows: std::sync::Arc<Vec<Row>>,
    /// The rows on screen, in order. When the declarations are collapsed this
    /// holds one [`Slot::Folded`] where the block used to be.
    display: std::sync::Arc<Vec<Slot>>,
    /// Raw row range of the current function's local declarations.
    declarations: Option<Range<usize>>,
    /// The current function's key: its signature address. Collapsed state is kept
    /// per function, like IDA's per-database fold state, so visiting another
    /// function and coming back leaves the declarations as the user left them.
    function: Option<u64>,
    collapsed: std::collections::HashSet<u64>,
    /// The placeholder row in both UI languages, indexed by `Lang::code_u8`.
    folded: std::sync::Arc<Vec<Row>>,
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
            display: std::sync::Arc::new(Vec::new()),
            declarations: None,
            function: None,
            collapsed: std::collections::HashSet::new(),
            folded: std::sync::Arc::new(Vec::new()),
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
        let declarations = local_declarations(&rows);
        self.rows = std::sync::Arc::new(
            rows.iter()
                .map(|(addr, text)| Row::new(*addr, text.clone()))
                .collect(),
        );
        self.declarations = declarations.as_ref().map(|(_, range)| range.clone());
        self.function = declarations.as_ref().map(|(function, _)| *function);
        self.folded = std::sync::Arc::new(match &self.declarations {
            Some(range) => {
                let addr = self
                    .rows
                    .get(range.start)
                    .map(|row| row.addr)
                    .unwrap_or_default();
                vec![Row::new(addr, COLLAPSED_ZH), Row::new(addr, COLLAPSED_EN)]
            }
            None => Vec::new(),
        });
        self.literals = literals;
        self.title = title;
        self.rebuild_display();
        self.cursor = self.cursor.min(self.display.len().saturating_sub(1));
        self.scroll_to_cursor();
        cx.notify();
    }

    /// Whether the current function's declarations are folded away.
    fn is_collapsed(&self) -> bool {
        self.declarations.is_some()
            && self
                .function
                .is_some_and(|function| self.collapsed.contains(&function))
    }

    /// Rebuild the visible-row table from the raw rows and the fold state.
    fn rebuild_display(&mut self) {
        let mut display = Vec::with_capacity(self.rows.len());
        match (&self.declarations, self.is_collapsed()) {
            (Some(range), true) => {
                display.extend((0..range.start).map(Slot::Row));
                display.push(Slot::Folded);
                display.extend((range.end..self.rows.len()).map(Slot::Row));
            }
            _ => display.extend((0..self.rows.len()).map(Slot::Row)),
        }
        self.display = std::sync::Arc::new(display);
    }

    /// Collapse or expand the current function's local declarations, the way
    /// IDA's Collapse/Uncollapse declarations replaces them with one comment.
    ///
    /// The cursor stays on the statement it was naming: a body row keeps its
    /// text and address as the rows above it disappear or come back, and a
    /// cursor inside the declarations lands on (or starts from) the single
    /// placeholder row. The fold state is remembered per function.
    pub fn set_local_declarations_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        let (Some(range), Some(function)) = (self.declarations.clone(), self.function) else {
            return;
        };
        if self.is_collapsed() == collapsed {
            return;
        }
        let hidden = range.len().saturating_sub(1);
        if collapsed {
            self.collapsed.insert(function);
            if self.cursor >= range.end {
                self.cursor -= hidden;
            } else if self.cursor > range.start {
                self.cursor = range.start;
            }
        } else {
            self.collapsed.remove(&function);
            if self.cursor > range.start {
                self.cursor += hidden;
            }
        }
        self.rebuild_display();
        self.cursor = self.cursor.min(self.display.len().saturating_sub(1));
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
        let row = self.shown_row(self.cursor)?;
        Some((Address(row.addr), row.text.to_string()))
    }

    /// The row painted at display index `ix`: a decompiled row, or the
    /// placeholder that stands in for the folded declarations.
    fn shown_row(&self, ix: usize) -> Option<&Row> {
        match *self.display.get(ix)? {
            Slot::Row(raw) => self.rows.get(raw),
            Slot::Folded => self
                .folded
                .get(crate::i18n::lang_of(&self.lang_cell).code_u8() as usize),
        }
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
        self.cursor = to.min(self.display.len().saturating_sub(1));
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
        let display = self.display.clone();
        let folded = self.folded.clone();
        let count = display.len();
        let cursor = self.cursor;
        let collapsed_now = self.is_collapsed();
        // The fold toggle sits on the first declaration when expanded and on the
        // single placeholder row when collapsed. Both are display index `start`.
        let fold_ix = self.declarations.as_ref().map(|range| range.start);
        // Fixed gutter width for the whole body: the numbers stay put while the
        // code clips at the pane edge, and two digits keep small functions from
        // producing a gutter narrower than their neighbours. The fold box keeps
        // its own column in every row so the numbers stay aligned.
        let digits = count.max(1).to_string().len().max(2);
        let gutter_w = digits as f32 * DIGIT_W + FOLD_W;
        let focus = self.focus.clone();
        let entity = cx.entity();
        let lang_ix = lang.code_u8() as usize;
        let list = uniform_list("pseudo-lines", count, move |range, _window, _cx| {
            let mut out = Vec::with_capacity(range.len());
            for ix in range {
                let slot = display[ix];
                let row = match slot {
                    Slot::Row(raw) => &rows[raw],
                    Slot::Folded => &folded[lang_ix],
                };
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
                                let target = this.shown_row(ix).map(|row| {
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
                let fold_control: gpui_kit::AnyElement = if fold_ix == Some(ix) {
                    let fold_focus = focus.clone();
                    let fold_entity = entity.clone();
                    div()
                        .id(("pseudo-fold", ix))
                        .test_support()
                        .w(px(FOLD_W - 3.0))
                        .h(px(11.0))
                        .mr(px(3.0))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(2.0))
                        .border_1()
                        .border_color(rgb(crate::theme::muted()))
                        .text_size(px(9.0))
                        .line_height(px(9.0))
                        .text_color(rgb(crate::theme::muted()))
                        .cursor_pointer()
                        .hover(|style| {
                            style
                                .border_color(rgb(crate::theme::accent()))
                                .text_color(rgb(crate::theme::accent()))
                                .bg(rgb(crate::theme::surface_2()))
                        })
                        .child(if collapsed_now { "+" } else { "-" })
                        .on_mouse_down(MouseButton::Left, move |_event, window, cx| {
                            // A fold box toggles; it must not also move the row
                            // cursor or reach the pane's focus handler.
                            cx.stop_propagation();
                            window.focus(&fold_focus, cx);
                            fold_entity.update(cx, |this, cx| {
                                this.set_local_declarations_collapsed(!collapsed_now, cx);
                            });
                        })
                        .into_any_element()
                } else {
                    div().w(px(FOLD_W)).flex_none().into_any_element()
                };
                out.push(
                    line.child(
                        // The address the row maps back to stays available on the
                        // gutter's tooltip without spending a second column.
                        div()
                            .id(("pseudo-gutter", ix))
                            .test_support()
                            .w(px(gutter_w))
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_end()
                            .text_color(rgb(crate::theme::listing().line_number))
                            .tooltip(move |window, cx| {
                                Tooltip::new(format!("{addr:016X}")).build(window, cx)
                            })
                            .child(fold_control)
                            .child(
                                div()
                                    .w(px(digits as f32 * DIGIT_W))
                                    .text_align(TextAlign::Right)
                                    .child(number),
                            ),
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
            .id("pseudo-body")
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
                    let rows = this.display.len().saturating_sub(1);
                    let command = event.keystroke.modifiers.control;
                    match event.keystroke.key.as_str() {
                        "down" => this.move_cursor(this.cursor + 1),
                        "up" => this.move_cursor(this.cursor.saturating_sub(1)),
                        "pagedown" => this.move_cursor(this.cursor + 20),
                        "pageup" => this.move_cursor(this.cursor.saturating_sub(20)),
                        "home" => this.move_cursor(0),
                        "end" => this.move_cursor(rows),
                        // IDA's numpad `-`/`+`: the numpad keys arrive as plain
                        // "-" and "+" here, so the main-row keys work too.
                        // Ctrl+`-`/`+` stays bound to the shell's zoom.
                        "-" if !command => {
                            this.set_local_declarations_collapsed(true, cx);
                        }
                        "+" if !command => {
                            this.set_local_declarations_collapsed(false, cx);
                        }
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

        let body = body.child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(list.size_full()),
        );
        // IDA's pseudocode context menu: one declarations entry, whose wording
        // follows the current state (Collapse vs Uncollapse declarations).
        if self.declarations.is_some() {
            let menu_entity = cx.entity();
            let menu_label = if collapsed_now {
                crate::i18n::pick(lang, "展开局部变量声明", "Expand local declarations")
            } else {
                crate::i18n::pick(lang, "折叠局部变量声明", "Collapse local declarations")
            };
            let target = !collapsed_now;
            body.context_menu(move |menu, _window, _cx| {
                let menu_entity = menu_entity.clone();
                menu.item(
                    PopupMenuItem::new(menu_label).on_click(move |_event, _window, cx| {
                        menu_entity.update(cx, |this, cx| {
                            this.set_local_declarations_collapsed(target, cx);
                        });
                    }),
                )
            })
            .into_any_element()
        } else {
            body.into_any_element()
        }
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
    use gpui_kit::test::TestQueryExt;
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
                        view.replace(
                            std::sync::Arc::new(vec![
                                (0x140001000, "int main(int argc)".to_owned()),
                                (0x140001004, "  var_30 = 0;".to_owned()),
                                (
                                    0x140001008,
                                    "  return arg1->field_8 ? arg1->field_8 : \"Unknown exception\";"
                                        .to_owned(),
                                ),
                            ]),
                            vec![("\"Unknown exception\"".to_owned(), Address(0x140002000))],
                            "sub_140001000".to_owned(),
                            cx,
                        );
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

    /// A realistic L2 body: header comment, signature, register and stack locals
    /// (including the aggregate array form), then four body rows.
    fn declarative_rows() -> Vec<(u64, String)> {
        vec![
            (
                0x140001000,
                "// L2 structure recovery (2 blocks)".to_owned(),
            ),
            (0x140001000, "int64 sub_140001000(void* arg1) {".to_owned()),
            (
                0x140001000,
                "    uint64 v1;                                    // rbx".to_owned(),
            ),
            (
                0x140001000,
                "    uint32 v2;                                    // rax".to_owned(),
            ),
            (
                0x140001000,
                "    uint8 var_30[0x28];                           // [rsp+30h]".to_owned(),
            ),
            (0x140001000, "    v1 = 0;".to_owned()),
            (0x140001004, "    v2 = (uint32)v1;".to_owned()),
            (0x140001008, "    return v2;".to_owned()),
            (0x14000100c, "}".to_owned()),
        ]
    }

    fn open_rows(
        cx: &mut TestAppContext,
        rows: Vec<(u64, String)>,
    ) -> (WindowHandle<Root>, Entity<PseudoView>) {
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
                        view.replace(
                            std::sync::Arc::new(rows),
                            Vec::new(),
                            "sub_140001000".to_owned(),
                            cx,
                        );
                        view
                    })
                },
            )
            .expect("open test window");
            (window.downcast::<Root>().expect("Root"), content)
        })
    }

    #[test]
    fn declarations_are_the_block_after_the_signature() {
        let rows = declarative_rows();
        assert_eq!(
            local_declarations(&rows),
            Some((0x140001000, 2..5)),
            "the three declarations sit right below the signature"
        );
        // Without a signature, or when the body comes first, there is no block:
        // `return 0;` must not be mistaken for a declaration of a type `return`.
        assert!(local_declarations(&[(0, "int main()".to_owned())]).is_none());
        assert!(
            local_declarations(&[
                (0, "int main() {".to_owned()),
                (4, "    return 0;".to_owned()),
                (8, "    uint32 v1;".to_owned()),
            ])
            .is_none()
        );
        // A function with no locals has nothing to fold.
        assert!(
            local_declarations(&[
                (0, "int main() {".to_owned()),
                (4, "    return 0;".to_owned()),
                (8, "}".to_owned()),
            ])
            .is_none()
        );
    }

    #[test]
    fn declaration_lines_exclude_body_statements_and_calls() {
        for text in [
            "    return sub_140001000;",
            "    return 0;",
            "    goto loc_140001000;",
            "    break;",
            "    continue;",
            "    __security_init_cookie();",
            "    qword_140035368 = sub_1400052e0;",
            "    var_30 = 0;",
            "    if (v1 != 0) {",
            "    } else {",
            "    // uint32 v1;",
            "    /* uint32 v1; */",
            "",
        ] {
            assert!(!is_declaration(text), "{text:?} is not a declaration");
        }
        for text in [
            "    __m128 v1;                                    // xmm0",
            "    uint8 var_30[0x28];                           // [rsp+30h]",
            "    int64 v5;",
        ] {
            assert!(is_declaration(text), "{text:?} is a declaration");
        }
    }

    #[gpui_kit::test]
    fn minus_collapses_declarations_and_plus_expands_them(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, declarative_rows());
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        // Cursor on the first body statement below the three declarations.
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 5));
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("-", cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert!(view.is_collapsed());
                assert_eq!(view.declarations, Some(2..5));
                assert_eq!(view.display.len(), 7, "three declarations become one row");
                assert_eq!(view.display[2], Slot::Folded);
                assert_eq!(view.display[3], Slot::Row(5));
                assert_eq!(view.cursor, 3, "the cursor keeps naming the body statement");
                let (addr, text) = view.cursor_row().expect("body row");
                assert_eq!(addr, Address(0x140001000));
                assert_eq!(text, "    v1 = 0;");
                assert_eq!(
                    view.shown_row(2).expect("placeholder").text.as_ref(),
                    COLLAPSED_ZH
                );
            });
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.press("+", cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert!(!view.is_collapsed());
                assert_eq!(view.display.len(), 9);
                assert_eq!(view.cursor, 5, "expanding puts the cursor back on v1 = 0;");
                let (_, text) = view.cursor_row().expect("body row");
                assert_eq!(text, "    v1 = 0;");
            });
        });
    }

    #[gpui_kit::test]
    fn a_cursor_inside_the_declarations_lands_on_and_expands_from_the_placeholder(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, declarative_rows());
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        // Cursor on the second declaration row.
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 3));
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.press("-", cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert_eq!(
                    view.cursor, 2,
                    "the declarations become the placeholder row"
                );
                let (addr, text) = view.cursor_row().expect("placeholder");
                assert_eq!(addr, Address(0x140001000));
                assert_eq!(text, COLLAPSED_ZH);
            });
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.press("+", cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert_eq!(view.cursor, 2);
                assert_eq!(
                    view.cursor_row().expect("first declaration").1,
                    "    uint64 v1;                                    // rbx"
                );
            });
        });
    }

    #[gpui_kit::test]
    fn the_fold_state_is_remembered_per_function_and_keeps_the_language(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_handle, view) = open_rows(cx, declarative_rows());
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.set_local_declarations_collapsed(true, cx);
                view.lang_cell.store(
                    crate::i18n::Lang::En.code_u8(),
                    std::sync::atomic::Ordering::Relaxed,
                );
            });
        });
        // The same function is pushed again after an edit or language switch: the
        // rows are rebuilt, the fold stays, and the placeholder follows the UI language.
        let rows = declarative_rows();
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.replace(
                    std::sync::Arc::new(rows.clone()),
                    Vec::new(),
                    "sub_140001000".to_owned(),
                    cx,
                );
                assert!(view.is_collapsed());
                assert_eq!(view.display.len(), 7);
                assert_eq!(
                    view.shown_row(2).expect("placeholder").text.as_ref(),
                    COLLAPSED_EN
                );
            });
        });
        // Visiting another function starts expanded; coming back restores the fold.
        let mut other = declarative_rows();
        for (addr, _) in other.iter_mut() {
            *addr += 0x1000;
        }
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.replace(
                    std::sync::Arc::new(other),
                    Vec::new(),
                    "sub_140002000".to_owned(),
                    cx,
                );
                assert!(!view.is_collapsed());
                assert_eq!(view.display.len(), 9);
                view.replace(
                    std::sync::Arc::new(rows),
                    Vec::new(),
                    "sub_140001000".to_owned(),
                    cx,
                );
                assert!(view.is_collapsed());
                assert_eq!(view.display.len(), 7);
            });
        });
    }

    #[gpui_kit::test]
    fn clicking_the_fold_box_toggles_without_moving_the_row_cursor(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, declarative_rows());
        cx.update(|cx| view.update(cx, |view, _| view.cursor = 5));
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("pseudo-fold", 2usize), cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert!(view.is_collapsed());
                assert_eq!(
                    view.cursor, 3,
                    "the body row stays current, not the fold row"
                );
                assert_eq!(view.cursor_row().expect("body row").1, "    v1 = 0;");
            });
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("pseudo-fold", 2usize), cx);
        })
        .unwrap();
        cx.update(|cx| {
            view.read_with(cx, |view, _| {
                assert!(!view.is_collapsed());
                assert_eq!(view.cursor, 5);
            });
        });
    }

    #[gpui_kit::test]
    fn the_context_menu_collapses_and_expands_the_declarations(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open_rows(cx, declarative_rows());
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.right_click(("pseudo-code", 5usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let item = window.find_by_label("折叠局部变量声明");
            let id = item.path().last().cloned().expect("popup item path");
            window.within("pseudo-body").click(id, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| assert!(view.read(cx).is_collapsed()));
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.right_click(("pseudo-code", 2usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let item = window.find_by_label("展开局部变量声明");
            let id = item.path().last().cloned().expect("popup item path");
            window.within("pseudo-body").click(id, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| assert!(!view.read(cx).is_collapsed()));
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
