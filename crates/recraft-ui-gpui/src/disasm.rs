// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! The disassembly listing (ADR-016 S2).
//!
//! Shape mirrors `crates/recraft-ui`'s listing: one *item* per row of IDA's
//! item model, occupying 1..N visual lines (label above, code line, wrapped
//! comments below), virtualized by a prefix-sum table + binary search so the
//! 200k-row case costs the same as 200 rows (measured in `spike/listing-vh`).
//!
//! S2 scope: rendering, cursor, drag selection, Ctrl+C, wheel, `G`. Session
//! paging, `X`/`N`/`;` and the context menu land in S3–S5.

use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, ClipboardItem, Context, FocusHandle, MouseButton, MouseDownEvent, MouseMoveEvent,
    Render, ScrollDelta, ScrollEvent, TestSupportExt, Window, div, px, rgb,
};
use recraft_common::Address;
use recraft_core::DisasmLine;

pub const ROW_H: f32 = 20.0;
/// IDA moves anything that would overrun the comment column to the next line.
const COMMENT_WRAP: usize = 96;

const BG: u32 = 0x0e1013;
const ALT: u32 = 0x121418;
const CURSOR_BG: u32 = 0x1b2b33;
const SEL_BG: u32 = 0x264f78;
const ADDR: u32 = 0x7f7f7f;
const BYTES: u32 = 0xb0b0b0;
const MNEMONIC: u32 = 0x569cd6;
const OPERAND: u32 = 0xd4d4d4;
const LITERAL: u32 = 0x6a9955;
const COMMENT: u32 = 0x6a9955;
const LABEL: u32 = 0xdcdcaa;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tok {
    Addr,
    Bytes,
    Mnemonic,
    Operand,
    Literal,
}

fn color_of(tok: Tok) -> u32 {
    match tok {
        Tok::Addr => ADDR,
        Tok::Bytes => BYTES,
        Tok::Mnemonic => MNEMONIC,
        Tok::Operand => OPERAND,
        Tok::Literal => LITERAL,
    }
}

/// One row of the listing: 1 label line + 1 code line + N comment lines.
pub struct Item {
    pub addr: Address,
    pub label: Option<String>,
    pub code: Vec<(Tok, String)>,
    pub extra: Vec<String>,
}

impl Item {
    pub fn lines(&self) -> usize {
        1 + usize::from(self.label.is_some()) + self.extra.len()
    }

    pub fn height(&self) -> f32 {
        self.lines() as f32 * ROW_H
    }

    fn plain_code(&self) -> String {
        self.code
            .iter()
            .filter(|(tok, _)| *tok != Tok::Addr)
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// What Ctrl+C puts on the clipboard for this row, in IDA's order:
    /// the code line, then its comments on their own lines.
    pub fn copy_text(&self) -> String {
        let mut out = format!("{}  {}", addr_hex(self.addr), self.plain_code());
        for extra in &self.extra {
            out.push('\n');
            out.push_str(extra);
        }
        out
    }
}

fn addr_hex(addr: Address) -> String {
    if addr.0 > 0xffff_ffff {
        format!("{:016X}", addr.0)
    } else {
        format!("{:08X}", addr.0)
    }
}

fn wrap(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= COMMENT_WRAP {
        return vec![text.to_owned()];
    }
    chars
        .chunks(COMMENT_WRAP)
        .map(|chunk| chunk.iter().collect())
        .collect()
}

/// Adapter from the core's rendered line to a listing item.
///
/// `DisasmLine` already carries the idA-shaped pieces: `name` (label), the
/// per-line literal comment, the user comment and the xref comments.
pub fn items_from_lines(lines: &[DisasmLine]) -> Vec<Item> {
    lines
        .iter()
        .map(|line| {
            let mut code = vec![
                (Tok::Addr, addr_hex(line.addr)),
                (
                    Tok::Bytes,
                    line.bytes()
                        .iter()
                        .map(|b| format!("{b:02X}"))
                        .collect::<Vec<_>>()
                        .join(" "),
                ),
                (Tok::Mnemonic, line.mnemonic.clone()),
                (Tok::Operand, line.operands.trim_end().to_owned()),
            ];
            if let Some(literal) = &line.literal {
                code.push((Tok::Literal, format!("; {literal}")));
            }
            let mut extra = Vec::new();
            if let Some(comment) = &line.comment {
                let text = comment.trim();
                if !text.is_empty() {
                    let text = if text.starts_with(';') {
                        text.to_owned()
                    } else {
                        format!("; {text}")
                    };
                    extra.extend(wrap(&text));
                }
            }
            for xref in &line.xrefs {
                extra.extend(wrap(&format!("; {xref}")));
            }
            Item {
                addr: line.addr,
                label: line.name.as_ref().map(|name| format!("{name}:")),
                code,
                extra,
            }
        })
        .collect()
}

/// Demo rows for the empty state (`recraft-gpui` with no project).
pub fn demo_items() -> Vec<Item> {
    (0..5_000)
        .map(|i| {
            let addr = Address(0x1400_0000 + i * 4);
            Item {
                addr,
                label: if i % 250 == 0 {
                    Some(format!("sub_{:X}:", addr.0))
                } else {
                    None
                },
                code: vec![
                    (Tok::Addr, addr_hex(addr)),
                    (Tok::Bytes, "48 8B 05 12 34 56 78".to_owned()),
                    (Tok::Mnemonic, "mov".to_owned()),
                    (
                        Tok::Operand,
                        format!("rax, qword ptr [rip+0x{:X}]", i % 4096),
                    ),
                ],
                extra: if i % 7 == 0 {
                    vec![
                        "; 网络回调初始化，保持原寄存器状态".to_owned(),
                        format!("; 第 {i} 行的注释"),
                    ]
                } else {
                    Vec::new()
                },
            }
        })
        .collect()
}

pub struct DisasmView {
    items: Vec<Item>,
    /// Cumulative height of the items before `i`; `prefix.len() == items.len() + 1`.
    prefix: Vec<f32>,
    scroll: f32,
    cursor: usize,
    anchor: Option<usize>,
    head: Option<usize>,
    focus: FocusHandle,
    status: String,
    last_viewport_h: f32,
    /// Set when the last row on screen is near the end of the loaded window.
    want_more: bool,
}

// Accessors are used by the tests and by the S3 session wiring.
#[allow(dead_code)]
impl DisasmView {
    pub fn new(items: Vec<Item>, status: String, cx: &mut Context<Self>) -> Self {
        let prefix = Self::prefix_of(&items);
        Self {
            items,
            prefix,
            scroll: 0.0,
            cursor: 0,
            anchor: None,
            head: None,
            focus: cx.focus_handle(),
            status,
            last_viewport_h: 0.0,
            want_more: false,
        }
    }

    /// Replace the whole window (open project, jump to an address).
    pub fn replace(&mut self, items: Vec<Item>, status: String) {
        self.items = items;
        self.prefix = Self::prefix_of(&self.items);
        self.status = status;
        self.scroll = 0.0;
        self.cursor = 0;
        self.anchor = None;
        self.head = None;
        self.want_more = false;
    }

    /// Append the next page without moving the viewport (paging).
    pub fn append(&mut self, items: Vec<Item>) {
        if items.is_empty() {
            return;
        }
        self.items.extend(items);
        self.prefix = Self::prefix_of(&self.items);
        self.want_more = false;
    }

    /// True when the bottom of the loaded window is on screen.
    pub fn want_more(&self) -> bool {
        self.want_more
    }

    fn prefix_of(items: &[Item]) -> Vec<f32> {
        let mut prefix = Vec::with_capacity(items.len() + 1);
        prefix.push(0.0);
        let mut acc = 0.0;
        for item in items {
            acc += item.height();
            prefix.push(acc);
        }
        prefix
    }

    pub fn status(&self) -> &str {
        &self.status
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn selected(&self) -> Option<(usize, usize)> {
        self.anchor
            .zip(self.head)
            .map(|(a, b)| (a.min(b), a.max(b)))
    }

    /// First item that intersects the viewport.
    fn first_visible(&self) -> usize {
        let scroll = self.scroll.max(0.0);
        let mut lo = 0usize;
        let mut hi = self.items.len();
        while lo + 1 < hi {
            let mid = (lo + hi) / 2;
            if self.prefix[mid] <= scroll {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo.min(self.items.len().saturating_sub(1))
    }

    fn copy_text(&self) -> String {
        match self.selected() {
            Some((from, to)) => (from..=to)
                .filter_map(|i| self.items.get(i).map(Item::copy_text))
                .collect::<Vec<_>>()
                .join("\n"),
            None => self
                .items
                .get(self.cursor)
                .map(Item::copy_text)
                .unwrap_or_default(),
        }
    }

    fn select(&mut self, index: usize, extend: bool) {
        if !extend || self.anchor.is_none() {
            self.anchor = Some(index);
        }
        self.head = Some(index);
        self.cursor = index;
        self.reveal(index);
    }

    /// Keep the cursor inside the viewport when it moves by keyboard.
    fn reveal(&mut self, index: usize) {
        let Some(item) = self.items.get(index) else {
            return;
        };
        let top = self.prefix[index];
        let bottom = top + item.height();
        let h = self.last_viewport_h.max(ROW_H);
        if top < self.scroll {
            self.scroll = top;
        } else if bottom > self.scroll + h {
            self.scroll = bottom - h;
        }
    }

    fn scroll_by(&mut self, dy: f32) {
        let total = *self.prefix.last().unwrap_or(&0.0);
        let max = (total - self.last_viewport_h).max(0.0);
        self.scroll = (self.scroll + dy).clamp(0.0, max);
    }

    fn line_count(&self) -> usize {
        self.items.iter().map(Item::lines).sum()
    }
}

impl Render for DisasmView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport_h = window.viewport_size().height.as_f32();
        self.last_viewport_h = viewport_h;
        let total = *self.prefix.last().unwrap_or(&0.0);
        self.scroll = self.scroll.clamp(0.0, (total - viewport_h).max(0.0));

        let first = self.first_visible();
        let mut y = self.prefix[first] - self.scroll;
        let selected = self.selected();
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut last_drawn = first;

        for i in first..self.items.len() {
            if y > viewport_h {
                break;
            }
            let item = &self.items[i];
            let h = item.height();
            let in_sel = selected.is_some_and(|(a, b)| i >= a && i <= b);
            let bg = if i == self.cursor {
                CURSOR_BG
            } else if in_sel {
                SEL_BG
            } else if i % 2 == 0 {
                BG
            } else {
                ALT
            };
            let mut row = div()
                .id(("disasm-row", i))
                .test_support()
                .absolute()
                .top(px(y))
                .left_0()
                .w_full()
                .h(px(h))
                .bg(rgb(bg))
                .flex()
                .flex_col()
                .text_size(px(12.0))
                .line_height(px(ROW_H))
                .font_family("Consolas")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        window.focus(&this.focus, cx);
                        let extend = event.modifiers.shift;
                        this.select(i, extend);
                        cx.notify();
                    }),
                )
                .on_mouse_move(
                    cx.listener(move |this, event: &MouseMoveEvent, _window, cx| {
                        if this.anchor.is_some() && event.pressed_button == Some(MouseButton::Left)
                        {
                            this.head = Some(i);
                            this.cursor = i;
                            cx.notify();
                        }
                    }),
                );

            if let Some(label) = &item.label {
                row = row.child(
                    div()
                        .h(px(ROW_H))
                        .w_full()
                        .whitespace_nowrap()
                        .text_color(rgb(LABEL))
                        .child(label.clone()),
                );
            }
            let mut code_row = div()
                .h(px(ROW_H))
                .w_full()
                .flex()
                .flex_row()
                .whitespace_nowrap();
            for (tok, text) in &item.code {
                let width = match tok {
                    Tok::Addr => 130.0,
                    Tok::Bytes => 330.0,
                    Tok::Mnemonic => 70.0,
                    _ => 0.0,
                };
                let mut cell = div().h(px(ROW_H)).text_color(rgb(color_of(*tok)));
                if width > 0.0 {
                    cell = cell.w(px(width)).overflow_hidden();
                }
                code_row = code_row.child(cell.child(text.clone()));
            }
            row = row.child(code_row);
            for extra in &item.extra {
                row = row.child(
                    div()
                        .h(px(ROW_H))
                        .w_full()
                        .whitespace_nowrap()
                        // IDA's comment column: comments line up after operands.
                        .pl(px(530.0))
                        .text_color(rgb(COMMENT))
                        .child(extra.clone()),
                );
            }
            rows.push(row.into_any_element());
            last_drawn = i;
            y += h;
        }

        // Paging: the workspace appends the next page when the bottom is on screen.
        self.want_more = last_drawn + 2 >= self.items.len();

        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(rgb(BG))
            .track_focus(&self.focus)
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _window, cx| {
                let dy = match event.delta {
                    ScrollDelta::Lines(lines) => lines.y * ROW_H * 3.0,
                    ScrollDelta::Pixels(pixels) => pixels.y.as_f32(),
                };
                this.scroll_by(dy);
                cx.notify();
            }))
            .on_key_down(
                cx.listener(|this, event: &gpui_kit::KeyDownEvent, _window, cx| {
                    let command =
                        event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
                    match event.keystroke.key.as_str() {
                        "c" if command => {
                            let text = this.copy_text();
                            if !text.is_empty() {
                                cx.write_to_clipboard(ClipboardItem::new_string(text));
                            }
                        }
                        "down" => this.select(this.cursor + 1, event.keystroke.modifiers.shift),
                        "up" => this.select(
                            this.cursor.saturating_sub(1),
                            event.keystroke.modifiers.shift,
                        ),
                        "pagedown" => {
                            let step = (this.last_viewport_h / ROW_H).max(1.0) as usize;
                            this.select(
                                (this.cursor + step).min(this.items.len().saturating_sub(1)),
                                false,
                            );
                        }
                        "pageup" => {
                            let step = (this.last_viewport_h / ROW_H).max(1.0) as usize;
                            this.select(this.cursor.saturating_sub(step), false);
                        }
                        _ => return,
                    }
                    cx.notify();
                }),
            )
            .children(rows)
            .child(
                div()
                    .absolute()
                    .left_0()
                    .bottom_0()
                    .w_full()
                    .h(px(20.0))
                    .px_2()
                    .bg(rgb(0x14171b))
                    .text_size(px(11.0))
                    .text_color(rgb(0x98a2b3))
                    .child(format!(
                        "{} · {} 行 · {}",
                        self.status,
                        self.line_count(),
                        if self.is_empty() {
                            "空"
                        } else {
                            "Ctrl+C 复制 · 拖动选择"
                        }
                    )),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::base::Root;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, Bounds, Entity, TestAppContext, WindowBounds, WindowHandle, WindowOptions, size,
    };

    fn open(cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<DisasmView>) {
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
                |_window, cx| cx.new(|cx| DisasmView::new(demo_items(), "demo".to_owned(), cx)),
            )
            .expect("open test window");
            (window.downcast::<Root>().expect("Root"), content)
        })
    }

    #[gpui_kit::test]
    fn append_extends_the_listing_window(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_handle, view) = open(cx);
        let before = cx.update(|cx| view.read(cx).len());
        cx.update(|cx| view.update(cx, |view, _| view.append(demo_items())));
        let after = cx.update(|cx| view.read(cx).len());
        assert_eq!(after, before * 2);
        let want_more = cx.update(|cx| view.read(cx).want_more());
        assert!(!want_more);
    }

    #[gpui_kit::test]
    fn click_selects_one_row_and_drag_extends_the_selection(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("disasm-row", 2usize), cx);
            assert_eq!(view.read(cx).selected(), Some((2, 2)));
            assert_eq!(view.read(cx).cursor(), 2);

            let from = window.find(("disasm-row", 2usize)).bounds().center();
            let to = window.find(("disasm-row", 6usize)).bounds().center();
            window.drag(from, to, cx);
            let (a, b) = view.read(cx).selected().expect("drag produced a range");
            assert!(a <= 2 && b >= 6, "drag selected {a}..={b}");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn ctrl_c_copies_the_selected_rows(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("disasm-row", 3usize), cx);
            let shift = gpui_kit::Modifiers {
                shift: true,
                ..Default::default()
            };
            window.click_with_modifiers(("disasm-row", 6usize), shift, cx);
            assert_eq!(view.read(cx).selected(), Some((3, 6)));
            window.press("ctrl-c", cx);
            let copied = cx
                .read_from_clipboard()
                .and_then(|item| item.text())
                .unwrap_or_default();
            let code_lines: Vec<&str> = copied
                .lines()
                .filter(|line| line.contains("mov") || line.contains("; "))
                .collect();
            assert!(!code_lines.is_empty(), "clipboard was {copied:?}");
            assert!(copied.contains("1400000C"), "clipboard was {copied:?}");
            assert!(copied.contains("14000018"), "clipboard was {copied:?}");
        })
        .unwrap();
    }
}
