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

use gpui_kit::base::ElementExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Bounds, ClipboardItem, Context, Entity, EntityInputHandler, FocusHandle,
    MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Render, ScrollDelta, ScrollEvent,
    TestSupportExt, UTF16Selection, Window, div, rgb,
};
use recraft_common::Address;
use recraft_core::DisasmLine;
use std::sync::Arc;
use std::sync::atomic::AtomicU8;

use crate::i18n::{Lang, lang_of, pick, pick_owned};
use crate::metrics::px;

pub const ROW_H: f32 = 20.0;
/// The custom context menu's fixed width, row height and outer border.
const CTX_MENU_W: f32 = 220.0;
const CTX_MENU_ROW_H: f32 = 24.0;
const CTX_MENU_BORDER: f32 = 2.0;
/// IDA moves anything that would overrun the comment column to the next line.
const COMMENT_WRAP: usize = 96;
/// Fixed column where trailing comments and cross-reference comments start, in
/// unscaled pixels from the listing text's left edge.
const COMMENT_COLUMN: f32 = 530.0;
/// Space kept between the code and its trailing comment when the code itself
/// reaches or passes the comment column.
const COMMENT_GAP: f32 = 8.0;
/// Left inset of the listing text inside the pane. Without it the address column
/// sits flush against the neighbouring dock's border (the functions window).
const LISTING_PAD_X: f32 = 8.0;
/// Ask for the previous page once a wheel-up reaches this many rows from the start.
const EARLIER_MARGIN_ROWS: f32 = 3.0;

// Listing colours come from the active theme, so a switch repaints on the next frame.
fn bg_color() -> u32 {
    crate::theme::listing().bg
}
fn alt_color() -> u32 {
    crate::theme::listing().alt
}
fn cursor_bg_color() -> u32 {
    crate::theme::listing().cursor_bg
}
fn sel_bg_color() -> u32 {
    crate::theme::listing().sel_bg
}
fn addr_color() -> u32 {
    crate::theme::listing().addr
}
fn bytes_color() -> u32 {
    crate::theme::listing().bytes
}
fn mnemonic_color() -> u32 {
    crate::theme::listing().mnemonic
}
fn operand_color() -> u32 {
    crate::theme::listing().operand
}
fn literal_color() -> u32 {
    crate::theme::listing().literal
}
fn comment_color() -> u32 {
    crate::theme::listing().comment
}
fn label_color() -> u32 {
    crate::theme::listing().label
}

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
        Tok::Addr => addr_color(),
        Tok::Bytes => bytes_color(),
        Tok::Mnemonic => mnemonic_color(),
        Tok::Operand => operand_color(),
        Tok::Literal => literal_color(),
    }
}

/// Shaped width of `text` in the listing's font, in unscaled pixels (the same
/// units as the column widths the row's flex children ask for).
fn listing_text_width(window: &mut Window, text: &str) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let run = gpui_kit::TextRun {
        len: text.len(),
        font: gpui_kit::Font {
            family: "Consolas".into(),
            ..Default::default()
        },
        color: gpui_kit::hsla(0.0, 0.0, 0.0, 1.0),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let width = window
        .text_system()
        .layout_line(text, px(12.0), std::slice::from_ref(&run), None)
        .width
        .as_f32();
    width / crate::metrics::scale()
}

/// Where the code on `item` ends and where its trailing comment starts, both
/// in unscaled pixels from the listing text's left edge. Like IDA's comment
/// column, short code keeps the fixed column and long code pushes the comment
/// right by one gap.
fn comment_start(window: &mut Window, item: &Item, show_bytes: bool) -> (f32, f32) {
    let mut end = 130.0 + 70.0 + if show_bytes { 330.0 } else { 0.0 };
    for (tok, text) in &item.code {
        if matches!(tok, Tok::Addr | Tok::Bytes | Tok::Mnemonic) {
            continue;
        }
        end += listing_text_width(window, text);
    }
    (end, COMMENT_COLUMN.max(end + COMMENT_GAP))
}

/// One row of the listing: 1 label line + 1 code line (carrying the first
/// trailing comment when present) + N continuation and cross-reference lines.
pub struct Item {
    pub addr: Address,
    pub label: Option<String>,
    pub code: Vec<(Tok, String)>,
    /// First display line of the user's regular comment. It rides on the code
    /// row at the comment column, the way IDA appends `; note` to the instruction.
    pub trailing_comment: Option<String>,
    /// Continuation rows of the user's regular comment (later lines and wrapped
    /// text); each is drawn below the code row, aligned under `trailing_comment`.
    pub comment_extra: Vec<String>,
    /// Cross-reference comment rows. They stay on their own lines at the fixed
    /// comment column, like IDA's `; CODE XREF:` / `; DATA XREF:` rows.
    pub extra: Vec<String>,
    /// Raw regular-comment text without the listing's `;` prefix or wrapping.
    /// Newlines stay intact so `;` edits the stored text again.
    pub comment: Option<String>,
}

impl Item {
    pub fn lines(&self) -> usize {
        1 + usize::from(self.label.is_some()) + self.comment_extra.len() + self.extra.len()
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

    /// What Ctrl+C puts on the clipboard for this row, in IDA's order: the code
    /// line with its first trailing comment, then the continuation and
    /// cross-reference lines.
    pub fn copy_text(&self) -> String {
        let mut out = format!("{}  {}", addr_hex(self.addr), self.plain_code());
        if let Some(trailing) = &self.trailing_comment {
            out.push_str("  ");
            out.push_str(trailing);
        }
        for extra in self.comment_extra.iter().chain(self.extra.iter()) {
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
    let mut lines = Vec::new();
    for line in text.split('\n') {
        let chars: Vec<char> = line.chars().collect();
        if chars.is_empty() {
            lines.push(String::new());
        } else {
            lines.extend(
                chars
                    .chunks(COMMENT_WRAP)
                    .map(|chunk| chunk.iter().collect()),
            );
        }
    }
    lines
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
            let mut trailing_comment = None;
            let mut comment_extra = Vec::new();
            if let Some(comment) = &line.comment {
                let text = comment.trim();
                if !text.is_empty() {
                    let mut rows = Vec::new();
                    for row in text.split('\n') {
                        let text = if row.starts_with(';') {
                            row.to_owned()
                        } else {
                            format!("; {row}")
                        };
                        rows.extend(wrap(&text));
                    }
                    let mut rows = rows.into_iter();
                    if let Some(first) = rows.next() {
                        trailing_comment = Some(first);
                    }
                    comment_extra.extend(rows);
                }
            }
            let mut extra = Vec::new();
            for xref in &line.xrefs {
                extra.extend(wrap(&format!("; {xref}")));
            }
            Item {
                addr: line.addr,
                label: line.name.as_ref().map(|name| format!("{name}:")),
                code,
                trailing_comment,
                comment_extra,
                extra,
                comment: line.comment.clone(),
            }
        })
        .collect()
}

/// Actions the view cannot perform itself because they need the session.
/// The shell drains these after rendering (`Workspace::handle_commands`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    XrefsTo(Address),
    XrefsFrom(Address),
    Follow(Address),
    /// Follow a local-variable use row: select that exact pseudocode row, not
    /// just an address (declaration rows share the function's start address).
    FollowPseudoRow {
        addr: Address,
        row: usize,
    },
    /// IDA's double click / `Enter` on a listing row: follow what the line's operand
    /// names. The view has no session, so the workspace resolves the target
    /// (`operand_target`) and jumps there.
    FollowOperand(Address),
    Goto(Address),
    Rename(Address, String),
    Comment(Address, String),
    /// IDA's `Esc`: step back in the navigation history.
    Back,
    /// Step forward in the navigation history (the palette raises it).
    Forward,
    /// Mark the cursor address as code / data / unknown (`SetCodeData`).
    SetKind(recraft_common::Address, recraft_core::CodeData),
    /// IDA's `U`: undefine every listing item from `first` through `last`, in full.
    Undefine {
        first: Address,
        last: Address,
    },
    /// Define a function from the cursor address to `end`.
    DefineFunction(recraft_common::Address, recraft_common::Address),
    /// Undefine the function starting at the cursor address.
    UndefineFunction(recraft_common::Address),
    /// IDA's `A`: turn the cursor address, or the selected listing rows, into an
    /// ASCII string item. `last` is `None` for the cursor row and `Some(last row
    /// start)` when a multi-row selection supplies an explicit extent.
    MarkString {
        start: recraft_common::Address,
        last: Option<recraft_common::Address>,
    },
    /// `Ctrl+Z`: undo the last session edit.
    Undo,
    /// `Ctrl+Y`: redo the last undone edit.
    Redo,
    /// `Y`: ask the session for the current prototype, then open the prompt
    /// (the view has no session, so the workspace fills the text in).
    RequestPrototype(Address),
    /// Write the prototype back (`None` when the text was cleared).
    Prototype(Address, String),
    /// IDA's Tab: flip to the Decompile view of the function under the cursor.
    TogglePseudo,
}

gpui_kit::actions!(recraft, [TogglePseudo]);

/// IDA's quick-input bar: `G` go to address, `N` rename, `;` comment.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PromptKind {
    Goto,
    Rename,
    Comment,
    Prototype,
}

pub struct Prompt {
    pub kind: PromptKind,
    pub text: String,
    pub addr: Address,
}

impl Prompt {
    fn title(&self, lang: Lang) -> &'static str {
        match self.kind {
            PromptKind::Goto => pick(lang, "跳转到地址", "Jump to address"),
            PromptKind::Rename => pick(lang, "重命名", "Rename"),
            PromptKind::Comment => pick(lang, "注释", "Comment"),
            PromptKind::Prototype => pick(lang, "函数原型", "Function prototype"),
        }
    }
}

fn parse_addr(text: &str) -> Option<Address> {
    let text = text
        .trim()
        .trim_start_matches("0x")
        .trim_start_matches("0X");
    u64::from_str_radix(text, 16).ok().map(Address)
}

/// Where the right-click menu opened, in pane coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
struct MenuState {
    cursor: usize,
    x: f32,
    y: f32,
}

/// One entry of the `Ctrl+P` command palette. Both texts exist in every
/// language so a switch re-renders the open palette instead of rebuilding it.
#[derive(Clone, Copy)]
pub struct PaletteEntry {
    label: (&'static str, &'static str),
    hint: (&'static str, &'static str),
}

impl PaletteEntry {
    /// Entry text in `lang`.
    pub fn label(self, lang: Lang) -> &'static str {
        pick(lang, self.label.0, self.label.1)
    }

    /// Shortcut shown at the right edge, in `lang`.
    pub fn hint(self, lang: Lang) -> &'static str {
        pick(lang, self.hint.0, self.hint.1)
    }
}

pub const PALETTE: [PaletteEntry; 17] = [
    PaletteEntry {
        label: ("跳转到地址", "Jump to address"),
        hint: ("G", "G"),
    },
    PaletteEntry {
        label: ("重命名", "Rename"),
        hint: ("N", "N"),
    },
    PaletteEntry {
        label: ("注释", "Comment"),
        hint: (";", ";"),
    },
    PaletteEntry {
        label: ("交叉引用", "Cross references"),
        hint: ("X", "X"),
    },
    PaletteEntry {
        label: ("引用出去", "References out"),
        hint: ("Ctrl+J", "Ctrl+J"),
    },
    PaletteEntry {
        label: ("复制选中行", "Copy selected rows"),
        hint: ("Ctrl+C", "Ctrl+C"),
    },
    PaletteEntry {
        label: ("后退", "Back"),
        hint: ("Esc", "Esc"),
    },
    PaletteEntry {
        label: ("前进", "Forward"),
        hint: ("Ctrl+Y", "Ctrl+Y"),
    },
    PaletteEntry {
        label: ("撤销", "Undo"),
        hint: ("Ctrl+Z", "Ctrl+Z"),
    },
    PaletteEntry {
        label: ("重做", "Redo"),
        hint: ("Ctrl+Y", "Ctrl+Y"),
    },
    PaletteEntry {
        label: ("显示/隐藏字节列", "Show/hide bytes column"),
        hint: ("字节", "bytes"),
    },
    PaletteEntry {
        label: ("标为代码", "Mark as code"),
        hint: ("C", "C"),
    },
    PaletteEntry {
        label: ("标为数据", "Mark as data"),
        hint: ("D", "D"),
    },
    PaletteEntry {
        label: ("取消定义", "Undefine"),
        hint: ("U", "U"),
    },
    PaletteEntry {
        label: ("定义为函数", "Define as function"),
        hint: ("P", "P"),
    },
    PaletteEntry {
        label: ("取消函数", "Undefine function"),
        hint: ("", ""),
    },
    PaletteEntry {
        label: ("标为字符串", "Mark as string"),
        hint: ("A", "A"),
    },
];

/// `Ctrl+P` filter state.
pub struct Palette {
    pub filter: String,
    pub cursor: usize,
}

impl Palette {
    /// Indices of the entries whose label or hint contains the filter, in `lang`.
    pub fn matches(&self, lang: Lang) -> Vec<usize> {
        let needle = self.filter.to_lowercase();
        PALETTE
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                needle.is_empty()
                    || entry.label(lang).to_lowercase().contains(&needle)
                    || entry.hint(lang).to_lowercase().contains(&needle)
            })
            .map(|(ix, _)| ix)
            .collect()
    }
}

/// The configurable action behind a palette entry, when it has one. Entries
/// without a default key (mark code/data, define a function) keep their static
/// hint text instead.
fn palette_action(index: usize) -> Option<crate::shortcuts::ShortcutAction> {
    use crate::shortcuts::ShortcutAction as A;
    match index {
        0 => Some(A::ListingGoto),
        1 => Some(A::Rename),
        2 => Some(A::ListingComment),
        3 => Some(A::XrefsTo),
        4 => Some(A::XrefsFrom),
        5 => Some(A::Copy),
        6 => Some(A::ListingBack),
        7 => Some(A::ListingForward),
        8 => Some(A::ListingUndo),
        9 => Some(A::ListingRedo),
        13 => Some(A::ListingUndefine),
        16 => Some(A::ListingMarkString),
        _ => None,
    }
}

fn palette_hint_text(
    index: usize,
    entry: PaletteEntry,
    lang: Lang,
    shortcuts: &crate::shortcuts::SharedShortcuts,
) -> String {
    match palette_action(index) {
        Some(action) => crate::shortcuts::read(shortcuts).binding_label(action),
        None => entry.hint(lang).to_owned(),
    }
}

/// One row of the cross-reference window: IDA's Direction / Type / Address / Text
/// columns, plus the marker for the reference the cursor was on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XrefRow {
    /// The other end of the reference; following the row navigates here.
    pub addr: u64,
    /// Raw pseudocode row index when this window lists a local variable's uses.
    /// Those rows can share one address (declarations, the signature), so
    /// following needs the row identity rather than only the address.
    pub pseudo_row: Option<usize>,
    /// Address order, measured from where the question was asked: `true` = `Up`.
    pub up: bool,
    /// IDA's type letter: `p` call, `j` jump, `o` address taken, `r` read, `w` write.
    pub kind: char,
    /// Spelled-out type (`call`, `jump`, `offset`, `read`, `write`) for the tooltip.
    pub kind_name: &'static str,
    /// `main+14` / `.pdata:0000000140002500` spelling, the one the listing comments use.
    pub label: String,
    /// Instruction or data text at the other end.
    pub text: String,
    /// This row is the reference the cursor was on when the window opened.
    pub current: bool,
}

/// The cross-reference window IDA opens with `X` / `Ctrl+J`.
pub struct XrefView {
    pub title: String,
    pub rows: Vec<XrefRow>,
    /// Cursor into `rows`, moved with the arrow keys or a click.
    pub cursor: usize,
}

impl XrefView {
    /// The row the cursor is on.
    pub fn current(&self) -> Option<&XrefRow> {
        self.rows.get(self.cursor)
    }
}

/// One row as `Ctrl+C` copies it: direction, type, address and text, tab separated
/// like IDA's dialog columns.
pub fn xref_row_text(row: &XrefRow, lang: Lang) -> String {
    let direction = if row.current {
        pick(lang, "当前", "current")
    } else if row.up {
        pick(lang, "向上", "Up")
    } else {
        pick(lang, "向下", "Down")
    };
    format!("{direction}\t{}\t{}\t{}", row.kind, row.label, row.text)
}

pub struct DisasmView {
    items: Vec<Item>,
    /// Cumulative height of the items before `i`; `prefix.len() == items.len() + 1`.
    prefix: Vec<f32>,
    scroll: f32,
    /// Horizontal offset, `Shift+wheel` (IDA keeps columns aligned this way).
    hscroll: f32,
    cursor: usize,
    anchor: Option<usize>,
    head: Option<usize>,
    focus: FocusHandle,
    status: String,
    last_viewport_h: f32,
    /// Set when the last row on screen is near the end of the loaded window.
    want_more: bool,
    /// Set when a wheel-up reaches the start of the loaded window; the shell then
    /// prepends the page before it and shifts `scroll` so the visible rows stay put.
    want_earlier: bool,
    /// Commands waiting for the shell (they need the session).
    pending: Vec<Command>,
    /// Open cross-reference window, if any.
    xref: Option<XrefView>,
    /// Open quick-input bar (G / N / ;).
    prompt: Option<Prompt>,
    /// Open Ctrl+P command palette.
    palette: Option<Palette>,
    /// Uncommitted IME composition in the open prompt or palette filter field.
    ime_marked: Option<String>,
    /// Show the opcode-bytes column (IDA hides it by default).
    pub show_bytes: bool,
    /// Right-click menu (index into `PALETTE` plus where it opened); `None` = closed.
    menu: Option<MenuState>,
    /// Window-space bounds of the listing root, observed at prepaint. Mouse
    /// events carry window coordinates while the menu is positioned inside
    /// this root, so opening it must subtract this origin.
    window_bounds: Bounds<Pixels>,
    /// Shared language cell (0 = zh, 1 = en): the status line, the palette and
    /// the overlays read it on every frame so a switch is live.
    lang_cell: Arc<AtomicU8>,
    /// Live keyboard-shortcut bindings shared with the settings window.
    shortcuts: crate::shortcuts::SharedShortcuts,
}

// Accessors are used by the tests and by the S3 session wiring.
#[allow(dead_code)]
impl DisasmView {
    /// Move keyboard focus into the listing, the way clicking a row does. The dock
    /// selects a tab without touching focus, so a Tab toggle must hand the keyboard to
    /// the pane it just showed (otherwise the next Tab is still aimed at the hidden one).
    pub fn focus_view(&self, window: &mut gpui_kit::Window, cx: &mut gpui_kit::App) {
        window.focus(&self.focus, cx);
    }

    pub fn new(
        items: Vec<Item>,
        status: String,
        lang_cell: Arc<AtomicU8>,
        shortcuts: crate::shortcuts::SharedShortcuts,
        cx: &mut Context<Self>,
    ) -> Self {
        let prefix = Self::prefix_of(&items);
        Self {
            items,
            prefix,
            scroll: 0.0,
            hscroll: 0.0,
            cursor: 0,
            anchor: None,
            head: None,
            focus: cx.focus_handle(),
            status,
            last_viewport_h: 0.0,
            want_more: false,
            want_earlier: false,
            pending: Vec::new(),
            xref: None,
            prompt: None,
            palette: None,
            ime_marked: None,
            // Screenshot hook: open the context menu on the first frame.
            show_bytes: false,
            window_bounds: Bounds::default(),
            menu: if std::env::var("RECRAFT_GPUI_MENU").is_ok() {
                Some(MenuState {
                    cursor: 0,
                    x: 120.0,
                    y: 80.0,
                })
            } else {
                None
            },
            lang_cell,
            shortcuts,
        }
    }

    fn action_for(
        &self,
        keystroke: &gpui_kit::Keystroke,
    ) -> Option<crate::shortcuts::ShortcutAction> {
        crate::shortcuts::read(&self.shortcuts)
            .action_for(keystroke, crate::shortcuts::scope::LISTING)
    }

    fn shortcuts_match(
        &self,
        action: crate::shortcuts::ShortcutAction,
        keystroke: &gpui_kit::Keystroke,
    ) -> bool {
        crate::shortcuts::read(&self.shortcuts).matches(action, keystroke)
    }

    fn run_shortcut(&mut self, action: crate::shortcuts::ShortcutAction, cx: &mut Context<Self>) {
        use crate::shortcuts::ShortcutAction as A;
        match action {
            A::ToggleDecompile => self.pending.push(Command::TogglePseudo),
            A::XrefsTo => {
                if let Some(addr) = self.cursor_addr() {
                    self.pending.push(Command::XrefsTo(addr));
                }
            }
            A::XrefsFrom => {
                if let Some(addr) = self.cursor_addr() {
                    self.pending.push(Command::XrefsFrom(addr));
                }
            }
            A::Rename => {
                if let Some(addr) = self.cursor_addr() {
                    self.ime_marked = None;
                    self.prompt = Some(Prompt {
                        kind: PromptKind::Rename,
                        text: String::new(),
                        addr,
                    });
                }
            }
            A::Copy => {
                let text = self.copy_text();
                if !text.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            A::ListingGoto => {
                if let Some(addr) = self.cursor_addr() {
                    self.ime_marked = None;
                    self.prompt = Some(Prompt {
                        kind: PromptKind::Goto,
                        text: format!("{:016X}", addr.0),
                        addr,
                    });
                }
            }
            A::ListingComment => {
                if let Some(addr) = self.cursor_addr() {
                    self.ime_marked = None;
                    self.prompt = Some(Prompt {
                        kind: PromptKind::Comment,
                        // Like IDA, `;` edits the comment already on the row
                        // instead of starting from an empty field.
                        text: self
                            .items
                            .get(self.cursor)
                            .and_then(|item| item.comment.clone())
                            .unwrap_or_default(),
                        addr,
                    });
                }
            }
            A::ListingBack => self.pending.push(Command::Back),
            A::ListingForward => self.pending.push(Command::Forward),
            A::ListingFollow => {
                if let Some(addr) = self.cursor_addr() {
                    self.pending.push(Command::FollowOperand(addr));
                }
            }
            A::ListingPalette => {
                self.ime_marked = None;
                self.palette = Some(Palette {
                    filter: String::new(),
                    cursor: 0,
                });
            }
            A::ListingUndefine => {
                if let Some((first, last)) = self.selected_bounds() {
                    self.pending.push(Command::Undefine { first, last });
                }
            }
            A::ListingMarkString => {
                if let Some((first, last)) = self.selected_bounds() {
                    self.pending.push(Command::MarkString {
                        start: first,
                        last: (first != last).then_some(last),
                    });
                }
            }
            A::ListingPrototype => {
                if let Some(addr) = self.cursor_addr() {
                    self.pending.push(Command::RequestPrototype(addr));
                }
            }
            A::ListingUndo => self.pending.push(Command::Undo),
            A::ListingRedo => self.pending.push(Command::Redo),
            _ => return,
        }
        cx.notify();
    }

    /// The language the listing renders in.
    fn lang(&self) -> Lang {
        lang_of(&self.lang_cell)
    }

    /// Repaint after a language switch: the status line, the palette and the
    /// overlays read the shared cell, so a frame is all they need.
    pub fn relocalize(&mut self, cx: &mut Context<Self>) {
        cx.notify();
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
        self.want_earlier = false;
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

    /// Prepend an earlier page without moving the visible rows (paging up).
    ///
    /// Indices address `items`, so the cursor and drag selection move along with the
    /// rows they named. `scroll` gains the added height: an item that was at screen
    /// offset `prefix[i] - scroll` keeps the same offset after both sides grow by it.
    pub fn prepend(&mut self, items: Vec<Item>) {
        if items.is_empty() {
            return;
        }
        let added = Self::prefix_of(&items).pop().unwrap_or(0.0);
        let count = items.len();
        self.items.splice(0..0, items);
        self.prefix = Self::prefix_of(&self.items);
        self.scroll += added;
        self.cursor += count;
        if let Some(anchor) = self.anchor.as_mut() {
            *anchor += count;
        }
        if let Some(head) = self.head.as_mut() {
            *head += count;
        }
        self.want_more = false;
    }

    /// Open the quick-input bar (also used by the screenshot hook and, later, the
    /// command palette).
    pub fn open_prompt(&mut self, kind: PromptKind, addr: Address, text: String) {
        self.ime_marked = None;
        self.prompt = Some(Prompt { kind, text, addr });
    }

    /// Close the xref window (the Xrefs pane shows the same rows).
    pub fn close_xref(&mut self) {
        self.xref = None;
    }

    /// The cursor row as plain text (the AI panel attaches this).
    pub fn cursor_row_text(&self) -> String {
        self.copy_text()
    }

    /// Copy text without going through the clipboard (tests the fallback path).
    #[cfg(test)]
    pub fn copy_text_preview(&self) -> String {
        self.copy_text()
    }

    /// True when a quick-input bar is open (tests and the shell use this).
    pub fn prompt_open(&self) -> bool {
        self.prompt.is_some()
    }

    /// Run one command-palette entry by index into [`PALETTE`].
    /// Run one entry of the right-click menu (same actions as the palette).
    /// End of the function being defined: the next item that carries a label,
    /// else just past the last loaded row (IDA asks too, we guess the common case).
    fn next_boundary(&self) -> recraft_common::Address {
        let start = self.cursor;
        for item in self.items.iter().skip(start + 1) {
            if item.label.is_some() {
                return item.addr;
            }
        }
        self.items
            .last()
            .map(|item| recraft_common::Address::new(item.addr.0 + 0x10))
            .unwrap_or_else(|| {
                recraft_common::Address::new(self.cursor_addr().map(|a| a.0).unwrap_or(0))
            })
    }
    fn run_menu(&mut self, index: usize, cx: &mut Context<Self>) {
        self.menu = None;
        self.run_palette(index, cx);
    }

    pub fn run_palette(&mut self, index: usize, cx: &mut Context<Self>) {
        match index {
            0 => {
                if let Some(addr) = self.cursor_addr() {
                    self.open_prompt(PromptKind::Goto, addr, format!("{:016X}", addr.0));
                }
            }
            1 => {
                if let Some(addr) = self.cursor_addr() {
                    self.open_prompt(PromptKind::Rename, addr, String::new());
                }
            }
            2 => {
                if let Some(addr) = self.cursor_addr() {
                    self.open_prompt(PromptKind::Comment, addr, String::new());
                }
            }
            3 => {
                if let Some(addr) = self.cursor_addr() {
                    self.pending.push(Command::XrefsTo(addr));
                }
            }
            4 => {
                if let Some(addr) = self.cursor_addr() {
                    self.pending.push(Command::XrefsFrom(addr));
                }
            }
            6 => self.pending.push(Command::Back),
            7 => self.pending.push(Command::Forward),
            8 => self.pending.push(Command::Undo),
            9 => self.pending.push(Command::Redo),
            10 => self.show_bytes = !self.show_bytes,
            11 => {
                if let Some(addr) = self.cursor_addr() {
                    self.pending
                        .push(Command::SetKind(addr, recraft_core::CodeData::Code));
                }
            }
            12 => {
                if let Some(addr) = self.cursor_addr() {
                    self.pending
                        .push(Command::SetKind(addr, recraft_core::CodeData::Data));
                }
            }
            13 => {
                if let Some((first, last)) = self.selected_bounds() {
                    self.pending.push(Command::Undefine { first, last });
                }
            }
            14 => {
                if let Some(start) = self.cursor_addr() {
                    let end = self.next_boundary();
                    self.pending.push(Command::DefineFunction(start, end));
                }
            }
            15 => {
                if let Some(start) = self.cursor_addr() {
                    self.pending.push(Command::UndefineFunction(start));
                }
            }
            16 => {
                if let Some((first, last)) = self.selected_bounds() {
                    self.pending.push(Command::MarkString {
                        start: first,
                        last: (first != last).then_some(last),
                    });
                }
            }
            5 => {
                let text = self.copy_text();
                if !text.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            _ => {}
        }
    }

    /// True when the bottom of the loaded window is on screen.
    pub fn want_more(&self) -> bool {
        self.want_more
    }

    /// Take the wheel-up request raised at the start of the loaded window.
    pub fn take_want_earlier(&mut self) -> bool {
        std::mem::take(&mut self.want_earlier)
    }

    /// First row of the loaded window; paging up starts just before it.
    pub fn first_addr(&self) -> Option<Address> {
        self.items.first().map(|item| item.addr)
    }

    /// Drain the actions that need the session (the shell calls this each frame).
    pub fn take_commands(&mut self) -> Vec<Command> {
        std::mem::take(&mut self.pending)
    }

    /// Queue a command from a workspace test without driving the key handler.
    #[cfg(test)]
    pub fn push_for_test(&mut self, command: Command) {
        self.pending.push(command);
    }

    /// Show the cross-reference window IDA opens with `X` / `Ctrl+J`.
    ///
    /// The cursor starts on the reference the question came from (IDA opens the list
    /// on that row), so `Enter` follows the call the user was reading instead of the
    /// first row of the list.
    pub fn show_xrefs(&mut self, title: String, rows: Vec<XrefRow>) {
        let cursor = rows.iter().position(|row| row.current).unwrap_or_default();
        self.xref = Some(XrefView {
            title,
            rows,
            cursor,
        });
    }

    pub fn has_xrefs(&self) -> bool {
        self.xref.is_some()
    }

    /// Structured rows of the open cross-reference window, for workspace tests
    /// that inspect use letters without parsing the formatted pane mirror.
    #[cfg(test)]
    pub fn xref_rows_for_test(&self) -> Option<&[XrefRow]> {
        self.xref.as_ref().map(|xref| xref.rows.as_slice())
    }

    pub fn cursor_addr(&self) -> Option<Address> {
        self.items.get(self.cursor).map(|item| item.addr)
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

    /// First and last row addresses of the selection, or the cursor row when there is no
    /// anchor. The workspace turns the last start into the real item end with the listing
    /// walk, so long strings and multi-byte instructions are converted in full.
    fn selected_bounds(&self) -> Option<(Address, Address)> {
        let (first, last) = self.selected().unwrap_or((self.cursor, self.cursor));
        Some((self.items.get(first)?.addr, self.items.get(last)?.addr))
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

    pub fn select(&mut self, index: usize, extend: bool) {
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

    /// One wheel event: rows move unless `Shift` is held, then the columns do.
    ///
    /// gpui keeps the platform convention (`WM_MOUSEWHEEL`): a wheel pushed away from
    /// the user arrives as a positive delta, already multiplied by the OS "lines per
    /// notch" setting, and a positive delta moves content down or right — `list` and
    /// `uniform_list` implement that with a subtraction. The listing stores the offset
    /// of its first visible row instead, so the vertical value is subtracted here.
    ///
    /// `Shift+wheel` arrives on the horizontal axis: gpui moves the distance into `x`
    /// and zeroes `y`, so the columns must read `dx` (reading `dy` made the gesture a
    /// no-op, which is why the status bar promised a pan that never happened).
    fn apply_wheel(&mut self, delta: ScrollDelta, shift: bool) {
        let (dx, dy) = match delta {
            ScrollDelta::Lines(lines) => (lines.x * ROW_H, lines.y * ROW_H),
            ScrollDelta::Pixels(pixels) => (pixels.x.as_f32(), pixels.y.as_f32()),
        };
        if shift {
            self.hscroll = (self.hscroll - dx).max(0.0);
        } else {
            self.scroll_by(-dy);
            if dy > 0.0 && self.scroll <= EARLIER_MARGIN_ROWS * ROW_H {
                self.want_earlier = true;
            }
        }
    }

    fn line_count(&self) -> usize {
        self.items.iter().map(Item::lines).sum()
    }
}

impl DisasmView {
    /// Committed text of whichever quick-input field owns the keyboard.
    fn ime_base(&self) -> Option<String> {
        if let Some(palette) = &self.palette {
            Some(palette.filter.clone())
        } else {
            self.prompt.as_ref().map(|prompt| prompt.text.clone())
        }
    }

    fn ime_text(&self) -> Option<String> {
        let base = self.ime_base()?;
        Some(crate::ime::combined(&base, self.ime_marked.as_deref()))
    }

    fn ime_replace(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        composing: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(base) = self.ime_base() else {
            return;
        };
        let new_base = crate::ime::apply(&base, &mut self.ime_marked, range, text, composing);
        if let Some(palette) = self.palette.as_mut() {
            palette.filter = new_base;
            palette.cursor = 0;
        } else if let Some(prompt) = self.prompt.as_mut() {
            prompt.text = new_base;
        }
        cx.notify();
    }
}

impl EntityInputHandler for DisasmView {
    fn text_for_range(
        &mut self,
        range: std::ops::Range<usize>,
        adjusted_range: &mut Option<std::ops::Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let text = self.ime_text()?;
        crate::ime::text_for_range(&text, range, adjusted_range)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let text = self.ime_text()?;
        Some(crate::ime::selection_at_end(&text, None))
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        let base = self.ime_base()?;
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
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.ime_text()?.encode_utf16().count())
    }

    fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        self.prompt.is_some() || self.palette.is_some()
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.ime_text()?.encode_utf16().count())
    }
}

impl Render for DisasmView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = self.lang();
        if self.prompt.is_none() && self.palette.is_none() {
            self.ime_marked = None;
        }
        let ime_entity = cx.entity();
        let ime_focus = self.focus.clone();
        let ime_marked = self.ime_marked.clone();
        let viewport_h = window.viewport_size().height.as_f32();
        self.last_viewport_h = viewport_h;
        let total = *self.prefix.last().unwrap_or(&0.0);
        self.scroll = self.scroll.clamp(0.0, (total - viewport_h).max(0.0));

        let first = self.first_visible();
        let mut y = self.prefix[first] - self.scroll;
        let selected = self.selected();
        let hscroll = self.hscroll;
        let show_bytes = self.show_bytes;
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut last_drawn = first;

        for i in first..self.items.len() {
            if y > viewport_h {
                break;
            }
            let item = &self.items[i];
            let h = item.height();
            let row_addr = item.addr;
            let in_sel = selected.is_some_and(|(a, b)| i >= a && i <= b);
            let bg = if i == self.cursor {
                cursor_bg_color()
            } else if in_sel {
                sel_bg_color()
            } else if i % 2 == 0 {
                bg_color()
            } else {
                alt_color()
            };
            let mut row = div()
                .id(("disasm-row", i))
                .test_support()
                .absolute()
                .top(px(y))
                // `Shift+wheel` slides the columns under the fixed pane.
                .left(px(-hscroll))
                .w_full()
                .h(px(h))
                .bg(rgb(bg))
                .pl(px(LISTING_PAD_X))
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
                        // IDA: the second click of a double click follows the line's
                        // operand target — the string, global or callee it names.
                        if event.click_count >= 2 {
                            this.pending.push(Command::FollowOperand(row_addr));
                        }
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        window.focus(&this.focus, cx);
                        this.select(i, false);
                        let bounds = this.window_bounds;
                        let menu_w = px(CTX_MENU_W);
                        let menu_h = px(CTX_MENU_ROW_H * PALETTE.len() as f32 + CTX_MENU_BORDER);
                        let pointer_x = event.position.x - bounds.origin.x;
                        let pointer_y = event.position.y - bounds.origin.y;
                        let x = pointer_x.clamp(px(0.0), (bounds.size.width - menu_w).max(px(0.0)));
                        let y =
                            pointer_y.clamp(px(0.0), (bounds.size.height - menu_h).max(px(0.0)));
                        // When the menu is clamped upward near the bottom edge, the
                        // pointer lands on a later row. IDA highlights the item under
                        // the pointer, not item 0, so seed the active row from the
                        // menu's actual position.
                        let inner_y = pointer_y.as_f32() - y.as_f32() - CTX_MENU_BORDER / 2.0;
                        let cursor = (inner_y / CTX_MENU_ROW_H).floor().max(0.0) as usize;
                        this.menu = Some(MenuState {
                            cursor: cursor.min(PALETTE.len() - 1),
                            x: x.as_f32(),
                            y: y.as_f32(),
                        });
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
                        .text_color(rgb(label_color()))
                        .child(label.clone()),
                );
            }
            // User comments sit at IDA's comment column on the code row; the
            // continuation rows below share the first comment's exact column.
            let comment_layout = (item.trailing_comment.is_some()
                || !item.comment_extra.is_empty())
            .then(|| comment_start(window, item, show_bytes));
            let comment_at = comment_layout.map_or(COMMENT_COLUMN, |(_, column)| column);
            let mut code_row = div()
                .h(px(ROW_H))
                .w_full()
                .flex()
                .flex_row()
                .whitespace_nowrap();
            for (tok, text) in item
                .code
                .iter()
                .filter(|(tok, _)| show_bytes || *tok != Tok::Bytes)
            {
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
                if *tok == Tok::Addr {
                    cell = cell.child(
                        div()
                            .id(("disasm-addr", i))
                            .test_support()
                            .child(text.clone()),
                    );
                } else {
                    cell = cell.child(text.clone());
                }
                code_row = code_row.child(cell);
            }
            if let Some(trailing) = &item.trailing_comment {
                let gap = comment_layout.map_or(0.0, |(end, column)| (column - end).max(0.0));
                if gap > 0.0 {
                    code_row = code_row.child(div().w(px(gap)).flex_none());
                }
                code_row = code_row.child(
                    div()
                        .id(("disasm-trailing-comment", i))
                        .test_support()
                        .h(px(ROW_H))
                        .flex_none()
                        .whitespace_nowrap()
                        .text_color(rgb(comment_color()))
                        .child(trailing.clone()),
                );
            }
            row = row.child(code_row);
            for (slot, extra) in item.comment_extra.iter().enumerate() {
                row = row.child(
                    div()
                        .h(px(ROW_H))
                        .w_full()
                        .whitespace_nowrap()
                        .pl(px(comment_at))
                        .text_color(rgb(comment_color()))
                        .child(
                            div()
                                .id(("disasm-comment-extra", i * 1000 + slot))
                                .test_support()
                                .child(extra.clone()),
                        ),
                );
            }
            for extra in &item.extra {
                row = row.child(
                    div()
                        .h(px(ROW_H))
                        .w_full()
                        .whitespace_nowrap()
                        // IDA's comment column: cross-reference rows line up after operands.
                        .pl(px(COMMENT_COLUMN))
                        .text_color(rgb(comment_color()))
                        .child(extra.clone()),
                );
            }
            rows.push(row.into_any_element());
            last_drawn = i;
            y += h;
        }

        // Paging: the workspace appends the next page when the bottom is on screen.
        self.want_more = last_drawn + 2 >= self.items.len();

        let bounds_entity = cx.entity();
        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(rgb(bg_color()))
            .track_focus(&self.focus)
            .on_prepaint(move |bounds, _, cx| {
                bounds_entity.update(cx, |this, _| this.window_bounds = bounds);
            })
            // IDA's Tab lives only while the listing has focus: the binding is scoped by
            // this context so text fields (filter/edit bars) keep Tab traversal (D5).
            .key_context("recraft-listing")
            .on_action(cx.listener(|this, _: &TogglePseudo, _window, cx| {
                crate::shell::keylog("listing-action TogglePseudo");
                // The scoped binding keeps Tab away from focus traversal; the
                // action it maps to is looked up live so the user can move
                // Toggle Decompile (or bind Tab to another listing command).
                let tab = gpui_kit::Keystroke::parse("tab").expect("tab is a valid keystroke");
                if let Some(action) = this.action_for(&tab) {
                    this.run_shortcut(action, cx);
                }
            }))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _window, cx| {
                this.apply_wheel(event.delta, event.modifiers.shift);
                cx.notify();
            }))
            .on_key_down(
                cx.listener(move |this, event: &gpui_kit::KeyDownEvent, _window, cx| {
                    if event.keystroke.key == "tab" {
                        crate::shell::keylog("listing-keydown tab");
                    }
                    let command =
                        event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
                    // The right-click menu is the innermost layer: it owns Esc and Enter.
                    if let Some(cursor) = this.menu {
                        match event.keystroke.key.as_str() {
                            "escape" => this.menu = None,
                            "enter" => this.run_menu(cursor.cursor, cx),
                            "down" => {
                                this.menu = Some(MenuState {
                                    cursor: (cursor.cursor + 1).min(PALETTE.len() - 1),
                                    ..cursor
                                })
                            }
                            "up" => {
                                this.menu = Some(MenuState {
                                    cursor: cursor.cursor.saturating_sub(1),
                                    ..cursor
                                })
                            }
                            _ => {}
                        }
                        cx.notify();
                        return;
                    }
                    // The command palette owns the keys while it is open.
                    if this.palette.is_some() {
                        match event.keystroke.key.as_str() {
                            "escape" => this.palette = None,
                            "enter" => {
                                if let Some(palette) = this.palette.take()
                                    && let Some(ix) =
                                        palette.matches(this.lang()).get(palette.cursor).copied()
                                    {
                                        this.run_palette(ix, cx);
                                    }
                            }
                            "down" => {
                                let lang = this.lang();
                                if let Some(palette) = this.palette.as_mut() {
                                    let count = palette.matches(lang).len();
                                    if count > 0 {
                                        palette.cursor = (palette.cursor + 1).min(count - 1);
                                    }
                                }
                            }
                            "up" => {
                                if let Some(palette) = this.palette.as_mut() {
                                    palette.cursor = palette.cursor.saturating_sub(1);
                                }
                            }
                            "backspace" => {
                                if let Some(palette) = this.palette.as_mut() {
                                    palette.filter.pop();
                                    palette.cursor = 0;
                                }
                            }
                            // Printable text arrives through the IME/input handler.
                            _ => {}
                        }
                        cx.notify();
                        return;
                    }
                    // The quick-input bar swallows every key while it is open.
                    if this.prompt.is_some() {
                        match event.keystroke.key.as_str() {
                            "escape" => {
                                this.ime_marked = None;
                                this.prompt = None;
                            }
                            "enter" => {
                                let comment = this
                                    .prompt
                                    .as_ref()
                                    .is_some_and(|prompt| prompt.kind == PromptKind::Comment);
                                if comment && !command {
                                    // IDA's multiline text dialog: Enter starts a new
                                    // line and Ctrl+Enter accepts the comment.
                                    this.ime_marked = None;
                                    if let Some(prompt) = this.prompt.as_mut() {
                                        prompt.text.push('\n');
                                    }
                                } else {
                                    this.ime_marked = None;
                                    if let Some(prompt) = this.prompt.take() {
                                        let text = prompt.text.trim().to_owned();
                                        match prompt.kind {
                                            PromptKind::Goto => {
                                                if let Some(addr) = parse_addr(&text) {
                                                    this.pending.push(Command::Goto(addr));
                                                }
                                            }
                                            PromptKind::Rename => {
                                                if !text.is_empty() {
                                                    this.pending
                                                        .push(Command::Rename(prompt.addr, text));
                                                }
                                            }
                                            PromptKind::Comment => {
                                                this.pending
                                                    .push(Command::Comment(prompt.addr, text));
                                            }
                                            PromptKind::Prototype => {
                                                this.pending
                                                    .push(Command::Prototype(prompt.addr, text));
                                            }
                                        }
                                    }
                                }
                            }
                            "backspace" => {
                                if let Some(prompt) = this.prompt.as_mut() {
                                    prompt.text.pop();
                                }
                            }
                            // Printable text arrives through the IME/input handler.
                            _ => {}
                        }
                        cx.notify();
                        return;
                    }
                    // The cross-reference window owns the keys while it is open.
                    if this.xref.is_some() {
                        let key = event.keystroke.key.as_str();
                        match key {
                            "escape" => {
                                this.xref = None;
                                cx.notify();
                                return;
                            }
                            "down" | "up" | "home" | "end" => {
                                if let Some(xref) = this.xref.as_mut() {
                                    let last = xref.rows.len().saturating_sub(1);
                                    xref.cursor = match key {
                                        "down" => (xref.cursor + 1).min(last),
                                        "up" => xref.cursor.saturating_sub(1),
                                        "home" => 0,
                                        _ => last,
                                    };
                                }
                                cx.notify();
                                return;
                            }
                            "enter" => {
                                let follow = this
                                    .xref
                                    .as_ref()
                                    .and_then(|xref| xref.current())
                                    .map(|row| (Address(row.addr), row.pseudo_row));
                                if let Some((addr, pseudo_row)) = follow {
                                    this.xref = None;
                                    this.pending.push(match pseudo_row {
                                        Some(row) => Command::FollowPseudoRow { addr, row },
                                        None => Command::Follow(addr),
                                    });
                                }
                                cx.notify();
                                return;
                            }
                            // IDA copies the selected row with the configured copy key.
                            _ if this.shortcuts_match(
                                crate::shortcuts::ShortcutAction::Copy,
                                &event.keystroke,
                            ) =>
                            {
                                let text = this
                                    .xref
                                    .as_ref()
                                    .and_then(|xref| xref.current())
                                    .map(|row| xref_row_text(row, lang));
                                if let Some(text) = text {
                                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                                }
                                cx.notify();
                                return;
                            }
                            _ => return,
                        }
                    }
                    if let Some(action) = this.action_for(&event.keystroke) {
                        this.run_shortcut(action, cx);
                        return;
                    }
                    match event.keystroke.key.as_str() {
                        "up" => this.select(
                            this.cursor.saturating_sub(1),
                            event.keystroke.modifiers.shift,
                        ),
                        "down" => this.select(this.cursor + 1, event.keystroke.modifiers.shift),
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
                    .bg(rgb(crate::theme::surface_1()))
                    .text_size(px(11.0))
                    .text_color(rgb(crate::theme::muted()))
                    .child(format!(
                        "{} · {} · {}",
                        self.status,
                        pick_owned(
                            lang,
                            format!("{} 行", self.line_count()),
                            format!("{} lines", self.line_count()),
                        ),
                        if self.is_empty() {
                            pick_owned(lang, "空".to_owned(), "empty".to_owned())
                        } else {
                            let binding = |action| {
                                crate::shortcuts::read(&self.shortcuts).binding_label(action)
                            };
                            pick_owned(
                                lang,
                                format!(
                                    "{} 引用 · {} 引用出去 · 双击/{} 跟随 · {} 复制 · 拖动选择 · Shift+滚轮横移",
                                    binding(crate::shortcuts::ShortcutAction::XrefsTo),
                                    binding(crate::shortcuts::ShortcutAction::XrefsFrom),
                                    binding(crate::shortcuts::ShortcutAction::ListingFollow),
                                    binding(crate::shortcuts::ShortcutAction::Copy),
                                ),
                                format!(
                                    "{} xrefs · {} xrefs from · double-click/{} follows · {} copy · drag to select · Shift+wheel pans",
                                    binding(crate::shortcuts::ShortcutAction::XrefsTo),
                                    binding(crate::shortcuts::ShortcutAction::XrefsFrom),
                                    binding(crate::shortcuts::ShortcutAction::ListingFollow),
                                    binding(crate::shortcuts::ShortcutAction::Copy),
                                ),
                            )
                        }
                    )),
            )
            // Cross-reference window (IDA's `xrefs to …` / `xrefs from …`).
            .children(
                self.xref
                    .as_ref()
                    .map(|xref| xref_panel(xref, lang, &self.shortcuts, cx)),
            )
            // Quick-input bar (G / N / ;).
            .children(
                self.prompt
                    .as_ref()
                    .map(|prompt| {
                        prompt_panel(
                            prompt,
                            lang,
                            ime_marked.as_deref(),
                            ime_focus.clone(),
                            ime_entity.clone(),
                        )
                    }),
            )
            // Command palette (Ctrl+P).
            .children(
                self.menu
                    .map(|menu| menu_panel(menu, lang, &self.shortcuts, cx)),
            )
            .children(
                self.palette
                    .as_ref()
                    .map(|palette| {
                        palette_panel(
                            palette,
                            lang,
                            ime_marked.as_deref(),
                            ime_focus.clone(),
                            ime_entity.clone(),
                            &self.shortcuts,
                        )
                    }),
            )
    }
}

/// Render the cross-reference window as an overlay on the listing.
///
/// The window is a floating box, so it has to take the mouse itself: a click
/// selects the row, a double click follows it (IDA and the egui dialog both
/// work that way), and `block_mouse_except_scroll` keeps a click on the box's
/// own background from reaching the listing row underneath.
fn xref_panel(
    xref: &XrefView,
    lang: Lang,
    shortcuts: &crate::shortcuts::SharedShortcuts,
    cx: &mut Context<DisasmView>,
) -> AnyElement {
    let listing = crate::theme::listing();
    // Column widths follow IDA's window: a narrow gutter for the current-reference
    // arrow, then Direction, Type, Address and the text at the other end.
    let gutter_w = 14.0;
    let dir_w = 46.0;
    let type_w = 28.0;
    let addr_w = 180.0;
    let mut panel = div()
        .id("xref-panel")
        .test_support()
        // Without this the panel has no hitbox of its own and a click lands on
        // the listing row that happens to be under the window.
        .block_mouse_except_scroll()
        .absolute()
        .right_2()
        .top_2()
        .w(px(640.0))
        .max_h(px(460.0))
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(rgb(crate::theme::surface_2()))
        .border_1()
        .border_color(rgb(crate::theme::border_strong()))
        .rounded_md()
        .text_size(px(12.0))
        .font_family("Consolas")
        .child(
            div()
                .h(px(24.0))
                .px_2()
                .flex()
                .items_center()
                .border_b_1()
                .border_color(rgb(crate::theme::border()))
                .text_color(rgb(crate::theme::accent()))
                .child(div().flex_1().min_w_0().child(xref.title.clone()))
                .child(
                    div()
                        .id(("xref-close", 0usize))
                        .test_support()
                        .w(px(18.0))
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .text_size(px(13.0))
                        .text_color(rgb(crate::theme::muted()))
                        .cursor_pointer()
                        .hover(|style| {
                            style
                                .bg(rgb(crate::theme::surface_1()))
                                .text_color(rgb(crate::theme::text()))
                        })
                        .child("×")
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.xref = None;
                            cx.notify();
                        })),
                ),
        )
        .child(
            div()
                .h(px(18.0))
                .px_2()
                .flex()
                .items_center()
                .bg(rgb(crate::theme::surface_1()))
                .border_b_1()
                .border_color(rgb(crate::theme::border()))
                .text_size(px(10.5))
                .text_color(rgb(crate::theme::muted()))
                .child(div().w(px(gutter_w)))
                .child(div().w(px(dir_w)).child(pick(lang, "方向", "Direction")))
                .child(
                    div()
                        .w(px(type_w))
                        .pl(px(4.0))
                        .child(pick(lang, "类型", "Type")),
                )
                .child(
                    div()
                        .w(px(addr_w))
                        .pl(px(6.0))
                        .child(pick(lang, "地址", "Address")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .pl(px(6.0))
                        .child(pick(lang, "文本", "Text")),
                ),
        );
    if xref.rows.is_empty() {
        panel = panel.child(
            div()
                .p_2()
                .text_color(rgb(crate::theme::muted()))
                .child(pick(lang, "没有引用", "No cross references")),
        );
    }
    for (slot, row) in xref.rows.iter().enumerate() {
        let addr = row.addr;
        let kind_name = row.kind_name;
        let direction = if row.current {
            pick(lang, "当前", "current")
        } else if row.up {
            pick(lang, "向上", "Up")
        } else {
            pick(lang, "向下", "Down")
        };
        let selected = slot == xref.cursor;
        let bg = if selected {
            rgb(crate::theme::selection())
        } else {
            rgb(crate::theme::surface_2())
        };
        panel = panel.child(
            div()
                .id(("xref-row", slot))
                .test_support()
                .h(px(18.0))
                .px_2()
                .flex()
                .items_center()
                .bg(bg)
                .whitespace_nowrap()
                .text_color(rgb(crate::theme::text()))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(crate::theme::surface_1())))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                        if event.click_count >= 2 {
                            let pseudo_row = this
                                .xref
                                .as_ref()
                                .and_then(|xref| xref.rows.get(slot))
                                .and_then(|row| row.pseudo_row);
                            this.xref = None;
                            this.pending.push(match pseudo_row {
                                Some(row) => Command::FollowPseudoRow {
                                    addr: Address(addr),
                                    row,
                                },
                                None => Command::Follow(Address(addr)),
                            });
                        } else if let Some(xref) = this.xref.as_mut() {
                            xref.cursor = slot;
                        }
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .w(px(gutter_w))
                        .flex_none()
                        .text_color(rgb(crate::theme::accent()))
                        .child(if row.current { "▶" } else { "" }),
                )
                .child(
                    div()
                        .id(("xref-dir", slot))
                        .test_support()
                        .w(px(dir_w))
                        .flex_none()
                        .text_color(rgb(crate::theme::muted()))
                        .child(direction),
                )
                .child(
                    div()
                        .id(("xref-kind", slot))
                        .test_support()
                        .w(px(type_w))
                        .pl(px(4.0))
                        .flex_none()
                        .text_color(rgb(crate::theme::text()))
                        .tooltip(move |window, cx| Tooltip::new(kind_name).build(window, cx))
                        .child(row.kind.to_string()),
                )
                .child(
                    div()
                        .id(("xref-addr", slot))
                        .test_support()
                        .w(px(addr_w))
                        .pl(px(6.0))
                        .flex_none()
                        .overflow_hidden()
                        .text_color(rgb(listing.addr))
                        .child(row.label.clone()),
                )
                .child(
                    div()
                        .id(("xref-text", slot))
                        .test_support()
                        .flex_1()
                        .min_w_0()
                        .pl(px(6.0))
                        .overflow_hidden()
                        .child(row.text.clone()),
                ),
        );
    }
    let position = if xref.rows.is_empty() {
        0
    } else {
        xref.cursor + 1
    };
    panel
        .child(
            div()
                .h(px(20.0))
                .px_2()
                .border_t_1()
                .border_color(rgb(crate::theme::border()))
                .text_size(px(11.0))
                .text_color(rgb(crate::theme::muted()))
                .child(pick_owned(
                    lang,
                    format!(
                        "行 {position} / {} · ↑↓ 选择 · Enter/双击 跟随 · {} 复制 · Esc 关闭",
                        xref.rows.len(),
                        crate::shortcuts::read(shortcuts)
                            .binding_label(crate::shortcuts::ShortcutAction::Copy)
                    ),
                    format!(
                        "Line {position} of {} · ↑↓ select · Enter/double-click follow · {} copy · Esc close",
                        xref.rows.len(),
                        crate::shortcuts::read(shortcuts)
                            .binding_label(crate::shortcuts::ShortcutAction::Copy)
                    ),
                )),
        )
        .into_any_element()
}

/// The quick-input dialog shared by `G` / `N` / `;` / prototype.
///
/// IDA opens its comment prompt (`Please enter text`) as a modal centred over
/// the main window; the other quick prompts stay a small bar near the top of
/// the listing. Follow that split: the comment field is centred in the view
/// behind a pointer-blocking layer, while the rest keep the top anchor.
fn prompt_panel(
    prompt: &Prompt,
    lang: Lang,
    ime_marked: Option<&str>,
    ime_focus: FocusHandle,
    view: Entity<DisasmView>,
) -> AnyElement {
    if prompt.kind == PromptKind::Comment {
        // IDA's "Please enter text" is a multiline editor: Enter starts a new
        // line, Ctrl+Enter accepts, and the dialog grows with the text. Its
        // prompt and hint sit on a header row so the full width belongs to
        // the comment field.
        let lines = crate::ime::editor_lines(&prompt.text, ime_marked, "▌");
        let dialog = div()
            .id("disasm-prompt-dialog")
            .test_support()
            .w(px(560.0))
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .gap_1()
            .bg(rgb(crate::theme::surface_2()))
            .border_1()
            .border_color(rgb(crate::theme::accent()))
            .rounded_md()
            .text_size(px(12.5))
            .font_family("Consolas")
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_color(rgb(crate::theme::muted()))
                            .child(prompt.title(lang)),
                    )
                    .child(div().text_color(rgb(crate::theme::muted())).child(pick(
                        lang,
                        "Enter 换行 · Ctrl+Enter 确认 · Esc 取消",
                        "Enter new line · Ctrl+Enter confirms · Esc cancels",
                    ))),
            )
            .child(
                div()
                    .w_full()
                    .relative()
                    .flex()
                    .flex_col()
                    .text_color(rgb(crate::theme::text()))
                    .children(
                        lines
                            .into_iter()
                            .map(|line| div().h(px(18.0)).whitespace_nowrap().child(line)),
                    )
                    .child(crate::ime::input_overlay(vec![ime_focus], view)),
            );
        return div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            // Like IDA's modal: clicks and wheel must not reach the rows behind.
            .occlude()
            .child(dialog)
            .into_any_element();
    }
    let dialog = div()
        .id("disasm-prompt-dialog")
        .test_support()
        .w(px(560.0))
        .min_h(px(34.0))
        .py_1()
        .px_3()
        .flex()
        .items_center()
        .gap_2()
        .bg(rgb(crate::theme::surface_2()))
        .border_1()
        .border_color(rgb(crate::theme::accent()))
        .rounded_md()
        .text_size(px(12.5))
        .font_family("Consolas")
        .child(
            div()
                .text_color(rgb(crate::theme::muted()))
                .child(prompt.title(lang)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .relative()
                .whitespace_nowrap()
                .text_color(rgb(crate::theme::text()))
                .child(format!("{}{}▌", prompt.text, ime_marked.unwrap_or("")))
                .child(crate::ime::input_overlay(vec![ime_focus], view)),
        )
        .child(div().text_color(rgb(crate::theme::muted())).child(pick(
            lang,
            "Enter 确认 · Esc 取消",
            "Enter confirms · Esc cancels",
        )));
    div()
        .absolute()
        .left_0()
        .right_0()
        .top(px(40.0))
        .flex()
        .justify_center()
        .child(dialog)
        .into_any_element()
}

/// The command palette overlay (`Ctrl+P`).
fn palette_panel(
    palette: &Palette,
    lang: Lang,
    ime_marked: Option<&str>,
    ime_focus: FocusHandle,
    view: Entity<DisasmView>,
    shortcuts: &crate::shortcuts::SharedShortcuts,
) -> AnyElement {
    let matches = palette.matches(lang);
    let colors = crate::theme::palette();
    let shown = format!("{}{}", palette.filter, ime_marked.unwrap_or(""));
    let filter = if shown.is_empty() {
        pick(lang, "输入命令…", "Type a command…").to_owned()
    } else {
        shown
    };
    let mut panel = div()
        .w(px(420.0))
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(rgb(crate::theme::surface_2()))
        .border_1()
        .border_color(rgb(crate::theme::border_strong()))
        .rounded_md()
        .text_size(px(12.5))
        .child(
            div()
                .h(px(28.0))
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .border_b_1()
                .border_color(rgb(crate::theme::border()))
                .child(div().text_color(rgb(crate::theme::accent())).child(">"))
                .child(
                    div()
                        .flex_1()
                        .relative()
                        .whitespace_nowrap()
                        .text_color(rgb(crate::theme::text()))
                        .child(filter)
                        .child(crate::ime::input_overlay(vec![ime_focus], view)),
                ),
        );
    for (row, ix) in matches.iter().enumerate() {
        let entry = PALETTE[*ix];
        let row_colors = menu_row_colors(colors, row == palette.cursor);
        panel = panel.child(
            div()
                .h(px(22.0))
                .px_2()
                .flex()
                .items_center()
                .justify_between()
                .bg(rgb(row_colors.bg))
                .child(
                    div()
                        .text_color(rgb(row_colors.fg))
                        .child(entry.label(lang)),
                )
                .child(
                    div()
                        .text_color(rgb(crate::theme::muted()))
                        .child(palette_hint_text(*ix, entry, lang, shortcuts)),
                ),
        );
    }
    div()
        .absolute()
        .top(px(80.0))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .child(panel)
        .into_any_element()
}

/// Colours shared by the listing's floating command lists. Both the normal
/// surface and the selection wash come from the active palette; keeping the
/// foreground here as well prevents a light-theme selection from inheriting
/// the dark-theme row colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MenuRowColors {
    bg: u32,
    fg: u32,
}

fn menu_row_colors(palette: crate::theme::Palette, selected: bool) -> MenuRowColors {
    MenuRowColors {
        bg: if selected {
            palette.selection
        } else {
            palette.surface_2
        },
        fg: palette.text,
    }
}

/// The right-click menu overlay at the cursor row.
fn menu_panel(
    menu: MenuState,
    lang: Lang,
    shortcuts: &crate::shortcuts::SharedShortcuts,
    cx: &mut Context<DisasmView>,
) -> AnyElement {
    let cursor = menu.cursor;
    let colors = crate::theme::palette();
    let mut list = div().flex().flex_col();
    for (index, entry) in PALETTE.iter().enumerate() {
        let row_colors = menu_row_colors(colors, index == cursor);
        list = list.child(
            div()
                .id(("ctx-menu", index))
                .test_support()
                .h(px(CTX_MENU_ROW_H))
                .px_2()
                .flex()
                .items_center()
                .gap_3()
                .bg(rgb(row_colors.bg))
                .text_color(rgb(row_colors.fg))
                .text_size(px(12.0))
                .cursor_pointer()
                .on_mouse_move(
                    cx.listener(move |this, _event: &MouseMoveEvent, _window, cx| {
                        if let Some(menu) = this.menu.as_mut()
                            && menu.cursor != index
                        {
                            menu.cursor = index;
                            cx.notify();
                        }
                    }),
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.run_menu(index, cx);
                }))
                .child(div().flex_1().child(entry.label(lang)))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(crate::theme::muted()))
                        .child(palette_hint_text(index, *entry, lang, shortcuts)),
                ),
        );
    }
    div()
        .absolute()
        .left(px(menu.x))
        .top(px(menu.y))
        .w(px(CTX_MENU_W))
        .flex()
        .flex_col()
        .bg(rgb(colors.surface_2))
        .border_1()
        .border_color(rgb(colors.border_strong))
        .rounded_sm()
        .shadow_lg()
        .child(list)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::base::Root;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, Bounds, Entity, TestAppContext, WindowBounds, WindowHandle, WindowOptions, size,
    };

    /// Listing fixture for the interaction tests: enough rows to scroll and page
    /// without a project or a session.
    fn sample_items() -> Vec<Item> {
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
                    trailing_comment: None,
                    comment_extra: Vec::new(),
                    extra: if i % 7 == 0 {
                        vec![
                            "; 网络回调初始化，保持原寄存器状态".to_owned(),
                            format!("; 第 {i} 行的注释"),
                        ]
                    } else {
                        Vec::new()
                    },
                    comment: None,
                }
            })
            .collect()
    }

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
                |_window, cx| {
                    cx.new(|cx| {
                        DisasmView::new(
                            sample_items(),
                            "demo".to_owned(),
                            Arc::new(AtomicU8::new(Lang::Zh.code_u8())),
                            crate::shortcuts::shared(Default::default()),
                            cx,
                        )
                    })
                },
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
        cx.update(|cx| view.update(cx, |view, _| view.append(sample_items())));
        let after = cx.update(|cx| view.read(cx).len());
        assert_eq!(after, before * 2);
        let want_more = cx.update(|cx| view.read(cx).want_more());
        assert!(!want_more);
    }

    /// Paging up prepends the earlier rows, so every existing index shifts. The
    /// cursor and the selected row must follow their addresses, and adding the
    /// page height to the scroll offset must leave them at the same screen position.
    #[gpui_kit::test]
    fn prepend_keeps_the_visible_rows_anchored(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_handle, view) = open(cx);
        cx.update(|cx| {
            view.update(cx, |view, _| {
                view.last_viewport_h = 400.0;
                let mut all = sample_items();
                let earlier = all.drain(..100).collect::<Vec<_>>();
                let added = DisasmView::prefix_of(&earlier).pop().unwrap_or(0.0);
                view.replace(all, "test".to_owned());
                view.scroll_by(200.0);
                view.select(5, false);
                let address = view.cursor_addr();
                let before_scroll = view.scroll;
                let before_top = view.prefix[5] - view.scroll;

                view.prepend(earlier);

                assert_eq!(view.cursor, 105);
                assert_eq!(view.cursor_addr(), address);
                assert_eq!(view.selected(), Some((105, 105)));
                assert_eq!(view.scroll, before_scroll + added);
                assert_eq!(view.prefix[105] - view.scroll, before_top);
                assert_eq!(view.items.len(), 5_000);
                assert_eq!(view.prefix.len(), view.items.len() + 1);
                assert!(!view.take_want_earlier());
            });
        });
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

    /// The reported defect: double-clicking `lea rcx, asc_1400183c0` did nothing, because
    /// the listing had no double-click handler at all. The view has no session, so it
    /// raises the row and lets the workspace resolve the operand.
    #[gpui_kit::test]
    fn double_click_asks_to_follow_the_row_operand(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.double_click(("disasm-row", 2usize), cx);
            assert_eq!(view.read(cx).cursor(), 2, "the row is still selected");
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(commands, vec![Command::FollowOperand(Address(0x1400_0008))]);
    }

    /// IDA's `Enter` follows the cursor row like a double click does.
    #[gpui_kit::test]
    fn enter_asks_to_follow_the_cursor_operand(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("disasm-row", 3usize), cx);
            window.press("enter", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(commands, vec![Command::FollowOperand(Address(0x1400_000C))]);
    }

    #[gpui_kit::test]
    fn x_raises_the_xref_command_for_the_cursor_row(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("disasm-row", 2usize), cx);
            window.press("x", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(commands, vec![Command::XrefsTo(Address(0x1400_0008))]);
    }

    #[gpui_kit::test]
    fn g_prefills_the_cursor_address_and_enter_raises_goto(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("disasm-row", 3usize), cx);
            window.press("g", cx);
            window.press("enter", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(commands, vec![Command::Goto(Address(0x1400_000C))]);
    }

    /// The reported defect: the listing's wheel was inverted against every other list
    /// (and against IDA), so a wheel pushed away from the user scrolled the code *down*.
    /// One notch is the OS "lines per notch" count already (3 by default), so it moves
    /// three rows — the old `* 3.0` turned that into nine.
    #[gpui_kit::test]
    fn wheel_up_scrolls_towards_the_start_of_the_listing(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let row = ("disasm-row", 4usize);

            window.scroll(row, ScrollDelta::Lines(gpui_kit::point(0.0, -3.0)), cx);
            assert_eq!(
                view.read(cx).scroll,
                3.0 * ROW_H,
                "wheel-down reveals the rows below"
            );

            // Precise deltas (trackpads) are already pixels: one row of them, not three.
            window.scroll(
                row,
                ScrollDelta::Pixels(gpui_kit::point(gpui_kit::px(0.0), gpui_kit::px(-25.0))),
                cx,
            );
            assert_eq!(view.read(cx).scroll, 3.0 * ROW_H + 25.0);

            window.scroll(row, ScrollDelta::Lines(gpui_kit::point(0.0, 3.0)), cx);
            assert_eq!(
                view.read(cx).scroll,
                25.0,
                "wheel-up reveals the rows above"
            );
        })
        .unwrap();
    }

    /// At the first loaded row a wheel-up cannot move the offset any further, so it
    /// asks the workspace for the previous page. A wheel-down there must not.
    #[gpui_kit::test]
    fn wheel_up_near_the_top_requests_the_earlier_page(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let row = ("disasm-row", 4usize);

            window.scroll(row, ScrollDelta::Lines(gpui_kit::point(0.0, -3.0)), cx);
            assert!(
                !view.update(cx, |view, _| view.take_want_earlier()),
                "wheel-down at the top scrolls into the loaded rows"
            );

            window.scroll(row, ScrollDelta::Lines(gpui_kit::point(0.0, 3.0)), cx);
            assert!(
                view.update(cx, |view, _| view.take_want_earlier()),
                "wheel-up back at the top asks for the page above"
            );
            assert!(
                !view.update(cx, |view, _| view.take_want_earlier()),
                "one wheel-up raises one paging request"
            );
        })
        .unwrap();
    }

    /// `Shift+wheel` reaches the pane on the horizontal axis, so the columns have to
    /// read `dx`; reading the row delta left `hscroll` untouched and the gesture dead.
    #[gpui_kit::test]
    fn shift_wheel_pans_the_columns_instead_of_the_rows(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_handle, view) = open(cx);
        cx.update(|cx| {
            view.update(cx, |view, _| {
                view.apply_wheel(ScrollDelta::Lines(gpui_kit::point(-3.0, 0.0)), true);
                assert_eq!(view.hscroll, 3.0 * ROW_H);
                assert_eq!(view.scroll, 0.0, "the rows stay put");

                view.apply_wheel(ScrollDelta::Lines(gpui_kit::point(3.0, 0.0)), true);
                assert_eq!(view.hscroll, 0.0, "the columns clamp at their start");

                view.apply_wheel(ScrollDelta::Lines(gpui_kit::point(0.0, -3.0)), false);
                assert_eq!(view.hscroll, 0.0, "a plain wheel leaves the columns alone");
                assert!(!view.take_want_earlier());
            });
        });
    }

    fn xref_row(addr: u64, up: bool, kind: char, current: bool) -> XrefRow {
        XrefRow {
            addr,
            pseudo_row: None,
            up,
            kind,
            kind_name: "call",
            label: format!("{addr:016X}"),
            text: "call main".to_owned(),
            current,
        }
    }

    /// Four rows for the click tests: two calls, a jump and a data read.
    fn xref_rows() -> Vec<XrefRow> {
        vec![
            xref_row(0x1400_0004, true, 'p', false),
            xref_row(0x1400_0008, false, 'j', false),
            xref_row(0x1400_000C, false, 'r', false),
            xref_row(0x1400_0010, false, 'p', false),
        ]
    }

    /// Open the cross-reference window on those rows for the click tests.
    fn open_xref(cx: &mut gpui_kit::App, view: &Entity<DisasmView>) {
        view.update(cx, |view, _| {
            view.show_xrefs("交叉引用 main".to_owned(), xref_rows());
        });
    }

    /// The window opens on the reference the cursor was on, not on the first row:
    /// `Enter` follows the call the user was reading.
    #[gpui_kit::test]
    fn xref_window_opens_on_the_current_reference(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update(|cx| {
            view.update(cx, |view, _| {
                let mut rows = xref_rows();
                rows[2].current = true;
                view.show_xrefs("交叉引用 main".to_owned(), rows);
            });
        });
        let _ = handle;
        assert_eq!(
            cx.update(|cx| view.read(cx).xref.as_ref().map(|xref| xref.cursor)),
            Some(2)
        );
    }

    #[gpui_kit::test]
    fn xref_click_selects_a_row_and_double_click_follows_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update(|cx| open_xref(cx, &view));
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("xref-row", 1usize), cx);
            assert_eq!(
                view.read(cx).xref.as_ref().map(|xref| xref.cursor),
                Some(1),
                "a click selects the row under the pointer"
            );
            // The window sits over the listing: the click must stop at its own
            // hitbox instead of selecting the disassembly row behind it.
            assert_eq!(view.read(cx).cursor(), 0);
            window.double_click(("xref-row", 1usize), cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(commands, vec![Command::Follow(Address(0x1400_0008))]);
        assert!(
            !cx.update(|cx| view.read(cx).has_xrefs()),
            "following closes the window"
        );
    }

    #[gpui_kit::test]
    fn xref_close_button_closes_the_window(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update(|cx| open_xref(cx, &view));
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("xref-close", 0usize), cx);
        })
        .unwrap();
        assert!(!cx.update(|cx| view.read(cx).has_xrefs()));
    }

    /// A local variable's use rows carry their exact pseudocode row: double
    /// click and Enter follow that line, not merely the shared address.
    #[gpui_kit::test]
    fn xref_follow_on_a_local_use_carries_the_exact_pseudocode_row(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        let focus = cx.update(|cx| view.read(cx).focus.clone());
        cx.update(|cx| {
            view.update(cx, |view, _| {
                let mut rows = xref_rows();
                rows[1].pseudo_row = Some(7);
                view.show_xrefs("交叉引用 v1".to_owned(), rows);
            });
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&focus, cx);
            window.render_frame(cx);
            window.click(("xref-row", 1usize), cx);
            window.press("enter", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::FollowPseudoRow {
                addr: Address(0x1400_0008),
                row: 7,
            }]
        );
        assert!(!cx.update(|cx| view.read(cx).has_xrefs()));
    }

    #[test]
    fn palette_filter_matches_hints_and_labels() {
        let all = Palette {
            filter: String::new(),
            cursor: 0,
        };
        assert_eq!(all.matches(Lang::Zh).len(), PALETTE.len());
        let rename = Palette {
            filter: "n".to_owned(),
            cursor: 0,
        };
        assert_eq!(rename.matches(Lang::Zh), vec![1]);
        let copy = Palette {
            filter: "ctrl+c".to_owned(),
            cursor: 0,
        };
        assert_eq!(copy.matches(Lang::Zh), vec![5]);
        let none = Palette {
            filter: "zzz".to_owned(),
            cursor: 0,
        };
        assert!(none.matches(Lang::Zh).is_empty());
    }
    #[test]
    fn menu_row_colors_follow_the_active_palette() {
        for palette in [crate::theme::LIGHT, crate::theme::DARK] {
            let normal = menu_row_colors(palette, false);
            let selected = menu_row_colors(palette, true);

            assert_eq!(normal.bg, palette.surface_2);
            assert_eq!(normal.fg, palette.text);
            assert_eq!(selected.bg, palette.selection);
            assert_eq!(selected.fg, palette.text);
            assert_ne!(normal.bg, selected.bg);
        }
    }

    /// A regular comment starts on the code row (`; first note` rides beside the
    /// instruction) and only its continuation lines take rows of their own. The
    /// listing remembers the raw text so re-editing gets the line breaks back.
    #[test]
    fn multiline_comment_rows_keep_their_breaks_in_the_listing() {
        let line = DisasmLine {
            addr: Address(0x1400_0000),
            len: 1,
            raw: [0x90; 15],
            mnemonic: "nop".to_owned(),
            operands: String::new(),
            name: None,
            comment: Some("first note\nsecond note".to_owned()),
            literal: None,
            segment: ".text".to_owned(),
            xrefs: Vec::new(),
            flags: recraft_core::Flags::code(),
        };
        let items = items_from_lines(&[line]);
        assert_eq!(items[0].trailing_comment.as_deref(), Some("; first note"));
        assert_eq!(items[0].comment_extra, vec!["; second note"]);
        assert!(
            items[0].extra.is_empty(),
            "user comments are not cross-reference rows"
        );
        assert_eq!(
            items[0].lines(),
            2,
            "only the code row and the one continuation row are drawn"
        );
        assert_eq!(items[0].comment.as_deref(), Some("first note\nsecond note"));
        assert!(
            items[0]
                .copy_text()
                .ends_with("  ; first note\n; second note"),
            "the first line rides on the code row and the second follows below"
        );
        assert_eq!(wrap("one\ntwo"), vec!["one", "two"]);
        assert_eq!(wrap("one\n"), vec!["one", ""]);
    }

    /// A single-line comment adds no row at all: it trails the code on the same
    /// line. Cross-reference comments keep their separate rows below, and copied
    /// rows keep that same order and spelling.
    #[test]
    fn single_line_comment_rides_on_the_code_row_while_xrefs_stay_below() {
        let line = DisasmLine {
            addr: Address(0x1400_0000),
            len: 1,
            raw: [0x90; 15],
            mnemonic: "nop".to_owned(),
            operands: String::new(),
            name: Some("start".to_owned()),
            comment: Some("inline note".to_owned()),
            literal: None,
            segment: ".text".to_owned(),
            xrefs: vec!["CODE XREF: main+4↑j".to_owned()],
            flags: recraft_core::Flags::code(),
        };
        let items = items_from_lines(&[line]);
        let item = &items[0];
        assert_eq!(item.trailing_comment.as_deref(), Some("; inline note"));
        assert!(item.comment_extra.is_empty());
        assert_eq!(item.extra, vec!["; CODE XREF: main+4↑j"]);
        assert_eq!(
            item.lines(),
            3,
            "label, code row with comment, one xref row"
        );
        let copied = item.copy_text();
        let mut lines = copied.lines();
        let code = lines.next().expect("code line");
        assert!(
            code.ends_with("  ; inline note"),
            "the comment is copied on the instruction's line: {copied:?}"
        );
        assert_eq!(lines.next(), Some("; CODE XREF: main+4↑j"));
    }

    #[gpui_kit::test]
    fn ctrl_p_runs_the_filtered_command(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("disasm-row", 1usize), cx);
            window.press("ctrl-p", cx);
            // "n" matches the 重命名 entry through its hint.
            window.press("n", cx);
            window.press("enter", cx);
        })
        .unwrap();
        let prompt_open = cx.update(|cx| view.read(cx).prompt_open());
        assert!(prompt_open, "Enter should open the rename bar");
    }

    #[gpui_kit::test]
    fn right_click_menu_runs_the_chosen_action(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_handle, view) = open(cx);
        // Right-click selects the row and opens the menu (index into PALETTE).
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.select(4, false);
                view.menu = Some(MenuState {
                    cursor: 3,
                    x: 10.0,
                    y: 10.0,
                });
                view.run_menu(3, cx);
            })
        });
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(commands, vec![Command::XrefsTo(Address(0x1400_0010))]);
        assert_eq!(cx.update(|cx| view.read(cx).menu), None);
    }

    /// Near the bottom edge the menu is clamped upward, so the pointer lands on
    /// a later item. Its hover highlight must be that item, and moving the mouse
    /// over other items must move the active row with it (Enter follows it too).
    #[gpui_kit::test]
    fn right_click_menu_highlight_follows_the_pointer(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let pointer = window.find(("disasm-row", 20usize)).bounds().center();
            window.right_click(("disasm-row", 20usize), cx);
            window.render_frame(cx);
            let menu = view.read(cx).menu.expect("row context menu opens");
            assert!(
                menu.y + CTX_MENU_ROW_H < pointer.y.as_f32(),
                "the menu should be clamped upward: menu at {}, pointer at {}",
                menu.y,
                pointer.y.as_f32()
            );
            let hit = (0..PALETTE.len())
                .find(|&index| {
                    let bounds = window.find(("ctx-menu", index)).bounds();
                    pointer.y >= bounds.origin.y
                        && pointer.y <= bounds.origin.y + bounds.size.height
                })
                .expect("the pointer rests on a menu item");
            assert_ne!(hit, 0, "the clamped menu puts the pointer past item 0");
            assert_eq!(
                menu.cursor, hit,
                "the highlighted item must be the item under the pointer"
            );

            window.hover(("ctx-menu", 3usize), cx);
            assert_eq!(view.read(cx).menu.expect("menu stays open").cursor, 3);
            window.hover(("ctx-menu", 8usize), cx);
            assert_eq!(view.read(cx).menu.expect("menu stays open").cursor, 8);
            window.hover(("ctx-menu", 3usize), cx);
            window.press("enter", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::XrefsTo(Address(0x1400_0000 + 20 * 4))]
        );
        assert_eq!(cx.update(|cx| view.read(cx).menu), None);
    }

    #[gpui_kit::test]
    fn y_requests_the_prototype_and_enter_writes_it_back(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("disasm-row", 3usize), cx);
            window.press("y", cx);
        })
        .unwrap();
        let addr = Address(0x1400_000C);
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(commands, vec![Command::RequestPrototype(addr)]);
        // The workspace answers with the prompt; submitting writes it back.
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.open_prompt(PromptKind::Prototype, addr, "int main(int argc)".to_owned());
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
            vec![Command::Prototype(addr, "int main(int argc)".to_owned())]
        );
    }
    #[gpui_kit::test]
    fn palette_defines_and_undefines_functions(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_handle, view) = open(cx);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.select(0, false);
                view.run_palette(14, cx);
                view.run_palette(15, cx);
            })
        });
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        let start = Address(0x1400_0000);
        assert_eq!(commands.len(), 2);
        match commands[0] {
            Command::DefineFunction(from, to) => {
                assert_eq!(from, start);
                assert!(to.0 > from.0, "the end must be past the start");
            }
            ref other => panic!("expected DefineFunction, got {other:?}"),
        }
        assert_eq!(commands[1], Command::UndefineFunction(start));
    }
    #[gpui_kit::test]
    fn palette_marks_the_cursor_as_code_or_data(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_handle, view) = open(cx);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.select(4, false);
                view.run_palette(11, cx);
                view.run_palette(12, cx);
                view.run_palette(13, cx);
            })
        });
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        let addr = Address(0x1400_0010);
        assert_eq!(
            commands,
            vec![
                Command::SetKind(addr, recraft_core::CodeData::Code),
                Command::SetKind(addr, recraft_core::CodeData::Data),
                Command::Undefine {
                    first: addr,
                    last: addr,
                },
            ]
        );
        assert_eq!(PALETTE[13].hint(Lang::En), "U");
        assert_eq!(PALETTE[13].label(Lang::En), "Undefine");
        assert_eq!(
            PALETTE[15].hint(Lang::En),
            "",
            "U belongs to Undefine, not to the separate function command"
        );
    }
    #[gpui_kit::test]
    fn palette_toggles_the_opcode_bytes_column(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_handle, view) = open(cx);
        let before = cx.update(|cx| view.read(cx).show_bytes);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.run_palette(10, cx);
            })
        });
        let after = cx.update(|cx| view.read(cx).show_bytes);
        assert_ne!(before, after, "the palette entry should flip the column");
        // IDA hides the column by default.
        assert!(!before);
    }
    /// The address column is inset from the pane's left edge instead of
    /// touching the neighbouring dock's border, and the inset stays inside the
    /// row rather than pushing its right edge out of the view.
    #[gpui_kit::test]
    fn address_column_is_inset_from_the_left_pane_border(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, _view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let row = window.find(("disasm-row", 0usize)).bounds();
            let addr = window.find(("disasm-addr", 0usize)).bounds();
            assert_eq!(
                addr.origin.x - row.origin.x,
                px(LISTING_PAD_X),
                "the address text starts LISTING_PAD_X inside the row: row={row:?} addr={addr:?}"
            );
            assert_eq!(
                row.size.width,
                px(900.0),
                "the inset must not widen the row past the listing view"
            );
        })
        .unwrap();
    }
    /// The user's comment is painted on the instruction's own row at IDA's
    /// comment column; continuation lines start on the following rows, aligned
    /// under the first `;`. With opcode bytes shown the code reaches past the
    /// fixed column, so the comment and its continuation rows move right with it.
    #[gpui_kit::test]
    fn trailing_comment_shares_the_code_row_and_continuations_align(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update(|cx| {
            view.update(cx, |view, _| {
                let mut items = sample_items();
                items[2].trailing_comment = Some("; first note".to_owned());
                items[2].comment_extra =
                    vec!["; second note".to_owned(), "; third note".to_owned()];
                view.replace(items, "demo".to_owned());
            });
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let row = window.find(("disasm-row", 2usize)).bounds();
            let trailing = window
                .find(("disasm-trailing-comment", 2usize))
                .bounds();
            let second = window
                .find(("disasm-comment-extra", 2usize * 1000))
                .bounds();
            let third = window
                .find(("disasm-comment-extra", 2usize * 1000 + 1))
                .bounds();
            let row_top = row.origin.y.as_f32();
            let row_left = row.origin.x.as_f32();
            let row_h = px(ROW_H).as_f32();
            let fixed = row_left + px(LISTING_PAD_X + COMMENT_COLUMN).as_f32();
            assert!(
                trailing.origin.y.as_f32() >= row_top
                    && trailing.origin.y.as_f32() + row_h <= row_top + row_h + 0.01,
                "the comment must sit on the code row: row={row:?} trailing={trailing:?}"
            );
            assert!(
                (trailing.origin.x.as_f32() - fixed).abs() < 0.01,
                "a short instruction leaves its comment at the fixed column: {trailing:?} vs {fixed}"
            );
            assert!(
                (second.origin.x.as_f32() - trailing.origin.x.as_f32()).abs() < 0.01
                    && (third.origin.x.as_f32() - trailing.origin.x.as_f32()).abs() < 0.01,
                "continuation rows align under the first comment: {trailing:?} {second:?} {third:?}"
            );
            assert!(
                second.origin.y.as_f32() >= row_top + row_h - 0.01
                    && second.origin.y.as_f32() < row_top + 2.0 * row_h,
                "the second comment line is the row below the code: row={row:?} second={second:?}"
            );
            assert!(
                third.origin.y.as_f32() >= row_top + 2.0 * row_h - 0.01,
                "the third comment line follows it: row={row:?} third={third:?}"
            );

            // With the opcode bytes column shown the code reaches beyond the
            // fixed comment column, like IDA when an operand overruns it.
            view.update(cx, |view, cx| {
                view.show_bytes = true;
                cx.notify();
            });
            window.render_frame(cx);
            let trailing = window
                .find(("disasm-trailing-comment", 2usize))
                .bounds();
            let second = window
                .find(("disasm-comment-extra", 2usize * 1000))
                .bounds();
            assert!(
                trailing.origin.x.as_f32() > fixed + px(50.0).as_f32(),
                "long code pushes the comment right of the fixed column: {trailing:?} vs {fixed}"
            );
            assert!(
                (second.origin.x.as_f32() - trailing.origin.x.as_f32()).abs() < 0.01,
                "continuations still align under the pushed comment: {trailing:?} {second:?}"
            );
            assert!(
                trailing.origin.y.as_f32() >= row_top
                    && trailing.origin.y.as_f32() < row_top + row_h,
                "the pushed comment stays on the code row: row={row:?} trailing={trailing:?}"
            );
        })
        .unwrap();
    }
    #[gpui_kit::test]
    fn ctrl_z_and_ctrl_y_raise_undo_and_redo(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("disasm-row", 0usize), cx);
            window.press("ctrl-z", cx);
            window.press("ctrl-y", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(commands, vec![Command::Undo, Command::Redo]);
    }

    #[gpui_kit::test]
    fn bare_u_undefines_the_cursor_or_whole_selection(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("disasm-row", 3usize), cx);
            window.press("u", cx);
        })
        .unwrap();
        let cursor = Address(0x1400_0000 + 3 * 4);
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::Undefine {
                first: cursor,
                last: cursor,
            }]
        );

        // Shift-click extends from the existing anchor; U sends the anchor and cursor
        // addresses, and the workspace derives the true item ends from the listing walk.
        cx.update_window(handle.into(), |_, window, cx| {
            let shift = gpui_kit::Modifiers {
                shift: true,
                ..Default::default()
            };
            window.click_with_modifiers(("disasm-row", 6usize), shift, cx);
            window.press("u", cx);
            window.press("ctrl-u", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::Undefine {
                first: cursor,
                last: Address(0x1400_0000 + 6 * 4),
            }],
            "the selected range is one command; Ctrl+U is not a listing shortcut"
        );
    }

    #[gpui_kit::test]
    fn bare_a_marks_the_cursor_or_whole_selection(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("disasm-row", 3usize), cx);
            window.press("a", cx);
        })
        .unwrap();
        let cursor = Address(0x1400_0000 + 3 * 4);
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::MarkString {
                start: cursor,
                last: None,
            }]
        );

        cx.update_window(handle.into(), |_, window, cx| {
            let shift = gpui_kit::Modifiers {
                shift: true,
                ..Default::default()
            };
            window.click_with_modifiers(("disasm-row", 6usize), shift, cx);
            window.press("a", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::MarkString {
                start: cursor,
                last: Some(Address(0x1400_0000 + 6 * 4)),
            }]
        );

        // Only unmodified A is IDA's MakeStrlit; other chords belong to whatever
        // binds them in the listing or the platform.
        cx.update_window(handle.into(), |_, window, cx| {
            window.press("ctrl-a", cx);
            window.press("alt-a", cx);
            window.press("shift-a", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert!(
            commands.is_empty(),
            "modified A must not raise MarkString: {commands:?}"
        );
    }

    #[gpui_kit::test]
    fn a_keeps_filtering_an_open_palette(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("disasm-row", 2usize), cx);
            view.update(cx, |view, cx| {
                view.palette = Some(Palette {
                    filter: String::new(),
                    cursor: 0,
                });
                cx.notify();
            });
            window.press("a", cx);
        })
        .unwrap();
        assert_eq!(
            cx.update(|cx| view.read(cx).palette.as_ref().map(|p| p.filter.clone())),
            Some("a".to_owned())
        );
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert!(commands.is_empty(), "the palette owns A while it is open");
    }

    #[gpui_kit::test]
    fn u_keeps_filtering_an_open_palette(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("disasm-row", 2usize), cx);
            view.update(cx, |view, cx| {
                view.palette = Some(Palette {
                    filter: String::new(),
                    cursor: 0,
                });
                cx.notify();
            });
            window.press("u", cx);
        })
        .unwrap();
        assert_eq!(
            cx.update(|cx| view.read(cx).palette.as_ref().map(|p| p.filter.clone())),
            Some("u".to_owned())
        );
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert!(commands.is_empty(), "the palette owns U while it is open");
    }

    #[gpui_kit::test]
    fn escape_raises_the_back_command(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("disasm-row", 0usize), cx);
            window.press("escape", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(commands, vec![Command::Back]);
    }
    #[gpui_kit::test]
    fn ctrl_j_raises_the_xrefs_from_command(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("disasm-row", 5usize), cx);
            window.press("ctrl-j", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(commands, vec![Command::XrefsFrom(Address(0x1400_0014))]);
    }

    /// IDA's multiline text dialog: Enter starts a new line for comments and
    /// Ctrl+Enter accepts. Other prompt kinds keep Enter as their submit key.
    #[gpui_kit::test]
    fn semicolon_opens_the_comment_dialog_and_enter_inserts_a_line_break(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("disasm-row", 2usize), cx);
            window.press(";", cx);
            assert!(view.read(cx).prompt_open());
            window.input("first line", cx);
            window.render_frame(cx);
            let one_line = window.find("disasm-prompt-dialog").bounds();
            window.press("enter", cx);
            window.input("second line", cx);
            window.render_frame(cx);
            let two_lines = window.find("disasm-prompt-dialog").bounds();
            assert!(
                two_lines.size.height > one_line.size.height,
                "the dialog grows to show the new line: {two_lines:?} vs {one_line:?}"
            );
            let centre = window.bounds().center();
            let dx = two_lines.center().x.as_f32() - centre.x.as_f32();
            let dy = two_lines.center().y.as_f32() - centre.y.as_f32();
            assert!(
                dx.abs() < 0.01 && dy.abs() < 0.01,
                "the grown dialog stays centred: {two_lines:?} vs {centre:?}"
            );
            let prompt = view
                .read(cx)
                .prompt
                .as_ref()
                .expect("Enter must keep the comment dialog open");
            assert_eq!(prompt.text, "first line\nsecond line");
            window.press("ctrl-enter", cx);
            assert!(
                !view.read(cx).prompt_open(),
                "Ctrl+Enter accepts the multiline comment"
            );
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::Comment(
                Address(0x1400_0008),
                "first line\nsecond line".to_owned()
            )]
        );
    }

    /// IDA prefills the text dialog when `;` re-edits a comment. Multiline
    /// comments come back with their line breaks intact.
    #[gpui_kit::test]
    fn semicolon_prefills_the_stored_multiline_comment(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update(|cx| {
            view.update(cx, |view, _| {
                view.items[2].comment = Some("old first\nold second".to_owned());
            });
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("disasm-row", 2usize), cx);
            window.press(";", cx);
            let prompt = view.read(cx).prompt.as_ref().expect("comment dialog");
            assert_eq!(prompt.text, "old first\nold second");
        })
        .unwrap();
    }

    /// IDA's `;` dialog is centred over the main window and modal, not a bar
    /// hanging from the top of the listing. Other quick prompts keep that
    /// top anchor.
    #[gpui_kit::test]
    fn comment_prompt_is_centred_and_modal_like_ida(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("disasm-row", 2usize), cx);
            window.press(";", cx);
            window.render_frame(cx);

            let dialog = window.find("disasm-prompt-dialog").bounds();
            let centre = window.bounds().center();
            let dx = dialog.center().x.as_f32() - centre.x.as_f32();
            let dy = dialog.center().y.as_f32() - centre.y.as_f32();
            assert!(
                dx.abs() < 0.01 && dy.abs() < 0.01,
                "the comment dialog must sit at the centre of the view: {dialog:?} vs {centre:?}"
            );
            assert!(
                dialog.origin.y > px(40.0),
                "the centred comment dialog must not stay the old top bar: {dialog:?}"
            );

            // Like IDA's modal dialog, it owns the pointer while it is up.
            window.click(("disasm-row", 5usize), cx);
            assert_eq!(
                view.read(cx).cursor,
                2,
                "a click behind the dialog must not move the listing cursor"
            );

            window.press("escape", cx);
            window.render_frame(cx);
            window.press("n", cx);
            window.render_frame(cx);
            let rename = window.find("disasm-prompt-dialog").bounds();
            assert!(
                rename.origin.y < dialog.origin.y,
                "the other quick prompts keep their top anchor: {rename:?} vs {dialog:?}"
            );
            assert_eq!(
                rename.origin.y.as_f32(),
                window.bounds().origin.y.as_f32() + 40.0,
                "the rename bar stays at the top of the listing"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn copy_falls_back_to_the_cursor_row_without_a_selection(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_handle, view) = open(cx);
        let text = cx.update(|cx| view.update(cx, |view, _| view.copy_text_preview()));
        assert!(text.starts_with("14000000"), "copy text was {text:?}");
        assert!(text.contains("mov"), "copy text was {text:?}");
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

    /// The window is IDA's four-column list: Direction, Type, Address, Text, with a
    /// gutter for the current-reference arrow.
    #[gpui_kit::test]
    fn xref_window_draws_four_columns(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update(|cx| open_xref(cx, &view));
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let dir = window.find(("xref-dir", 0usize)).bounds();
            let kind = window.find(("xref-kind", 0usize)).bounds();
            let addr = window.find(("xref-addr", 0usize)).bounds();
            let text = window.find(("xref-text", 0usize)).bounds();
            assert!(dir.origin.x < kind.origin.x, "{dir:?} vs {kind:?}");
            assert!(
                kind.origin.x + kind.size.width <= addr.origin.x,
                "{kind:?} vs {addr:?}"
            );
            assert!(
                addr.origin.x + addr.size.width <= text.origin.x,
                "{addr:?} vs {text:?}"
            );
            assert_eq!(addr.size.width, px(180.0));
            // All four cells sit on the same row.
            assert_eq!(dir.origin.y, text.origin.y);
        })
        .unwrap();
    }

    /// `Ctrl+C` in the xref window copies the selected row as tab-separated columns,
    /// not the listing underneath it.
    #[gpui_kit::test]
    fn ctrl_c_in_the_xref_window_copies_the_selected_row(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            // The listing owns the keyboard: focus it before the window covers row 0.
            window.click(("disasm-row", 0usize), cx);
            open_xref(cx, &view);
            window.render_frame(cx);
            window.press("down", cx);
            window.press("ctrl-c", cx);
        })
        .unwrap();
        let copied = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        assert!(
            copied.starts_with("向下\tj\t0000000014000008\t"),
            "clipboard was {copied:?}"
        );
    }

    /// Chinese text arrives through the IME/input handler for both the quick
    /// prompt and the command palette, with a separate composition preview.
    #[gpui_kit::test]
    fn ime_input_reaches_prompt_and_palette(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("disasm-row", 2usize), cx);
            window.press(";", cx);
            let bounds = Bounds {
                origin: Default::default(),
                size: size(px(560.0), px(34.0)),
            };
            let mut input = gpui_kit::test::TestInput::new(
                gpui_kit::ElementInputHandler::new(bounds, view.clone()),
                window,
            );
            input.compose_text(None, "zhong", None, cx);
            assert_eq!(view.read(cx).ime_marked.as_deref(), Some("zhong"));
            assert_eq!(
                view.read(cx).prompt.as_ref().map(|p| p.text.clone()),
                Some(String::new()),
                "preedit is not committed text"
            );
            input.commit_text("中文", cx);
            assert_eq!(view.read(cx).ime_marked, None);
            assert_eq!(
                view.read(cx).prompt.as_ref().map(|p| p.text.clone()),
                Some("中文".to_owned())
            );
            window.input("注释", cx);
            assert_eq!(
                view.read(cx).prompt.as_ref().map(|p| p.text.clone()),
                Some("中文注释".to_owned())
            );
            window.press("ctrl-enter", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(
            commands,
            vec![Command::Comment(
                Address(0x1400_0008),
                "中文注释".to_owned()
            )]
        );

        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("disasm-row", 2usize), cx);
            window.press("ctrl-p", cx);
            window.input("重命", cx);
            assert_eq!(
                view.read(cx).palette.as_ref().map(|p| p.filter.clone()),
                Some("重命".to_owned())
            );
            assert_eq!(view.read(cx).ime_marked, None);
        })
        .unwrap();
    }

    /// Hosts the listing at an offset so the menu-coordinate test sees a
    /// non-zero window origin for the view.
    struct OffsetHost {
        view: Entity<DisasmView>,
    }

    impl Render for OffsetHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .pt(px(50.0))
                .pl(px(70.0))
                .child(self.view.clone())
        }
    }

    /// Right-click coordinates are window-space; the menu is positioned inside
    /// the listing root. Offsetting the view inside a parent must not push the
    /// menu away from the pointer.
    #[gpui_kit::test]
    fn right_click_menu_opens_at_the_pointer_inside_the_listing(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let view = cx.update(|cx| {
            cx.new(|cx| {
                DisasmView::new(
                    sample_items(),
                    "demo".to_owned(),
                    Arc::new(AtomicU8::new(Lang::Zh.code_u8())),
                    crate::shortcuts::shared(Default::default()),
                    cx,
                )
            })
        });
        let handle = cx.update(|cx| {
            let bounds = Bounds {
                origin: Default::default(),
                size: size(px(1100.0), px(720.0)),
            };
            let (window, _wrapped) = gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |_window, cx| {
                    let view = view.clone();
                    cx.new(|_| OffsetHost { view })
                },
            )
            .expect("open test window");
            window.downcast::<Root>().expect("Root")
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let row = window.find(("disasm-row", 3usize)).bounds();
            let press = gpui_kit::point(
                row.origin.x + row.size.width / 2.0,
                row.origin.y + row.size.height / 2.0,
            );
            window.right_click(("disasm-row", 3usize), cx);
            window.render_frame(cx);
            let menu = view.read(cx).menu.expect("row context menu opens");
            let dx = menu.x - (press.x.as_f32() - 70.0);
            let dy = menu.y - (press.y.as_f32() - 50.0);
            assert!(
                dx.abs() <= 1.0 && dy.abs() <= 1.0,
                "menu at ({}, {}) should open at the pointer ({}, {}) relative to the listing",
                menu.x,
                menu.y,
                press.x.as_f32() - 70.0,
                press.y.as_f32() - 50.0
            );
        })
        .unwrap();
    }

    /// The listing resolves its commands through the shared binding table, so a
    /// remapped letter takes effect immediately and the old one stops firing.
    #[gpui_kit::test]
    fn custom_listing_bindings_replace_the_defaults(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = open(cx);
        cx.update(|cx| {
            let shared = view.read(cx).shortcuts.clone();
            let mut shortcuts = crate::shortcuts::write(&shared);
            shortcuts
                .set(
                    crate::shortcuts::ShortcutAction::ListingGoto,
                    crate::shortcuts::KeyChord::parse("f4").expect("f4"),
                )
                .unwrap();
            shortcuts
                .set(
                    crate::shortcuts::ShortcutAction::ToggleDecompile,
                    crate::shortcuts::KeyChord::parse("f13").expect("f13"),
                )
                .unwrap();
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(("disasm-row", 3usize), cx);
            window.press("g", cx);
            assert!(
                view.read(cx).prompt.is_none(),
                "the old G binding must no longer open Go to address"
            );
            window.press("f4", cx);
            assert!(matches!(
                view.read(cx).prompt.as_ref().map(|prompt| prompt.kind),
                Some(PromptKind::Goto)
            ));
            window.press("escape", cx);
            // Tab is still swallowed by the static listing binding, but the
            // configured toggle moved to F6 so Tab must do nothing.
            window.press("tab", cx);
            window.press("f13", cx);
        })
        .unwrap();
        let commands = cx.update(|cx| view.update(cx, |view, _| view.take_commands()));
        assert_eq!(commands, vec![Command::TogglePseudo]);
    }
}
